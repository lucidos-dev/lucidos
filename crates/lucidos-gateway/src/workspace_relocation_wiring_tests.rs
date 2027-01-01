use super::*;
use lucidos_gateway_base::registry::Provisioning;
use lucidos_gateway_storage::trash::{folder_identity, rename_exclusive};
use lucidos_gateway_storage::workspace_relocation::*;
use lucidos_gateway_storage::workspace_storage as storage;
use lucidos_home::workspace_relocation::RECORD_LIMIT;
use std::fs::{self, File};

impl GatewayState {
    async fn boot_all(&self) {
        self.boot_registered_workspaces(&[], Default::default())
            .await;
    }
}

fn legacy_fixture() -> (tempfile::TempDir, GatewayState, Workspace, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    let mut workspace = Workspace::gateway_provisioned(
        "notes".into(),
        "Notes".into(),
        Registry::default().allocate_port().unwrap(),
    );
    workspace.autostart = false;
    let source = workspace.resolve_dir(state.app_data());
    fs::create_dir_all(source.join(".lucidos")).unwrap();
    fs::write(source.join("notes.txt"), "keep my notes").unwrap();
    state
        .registry_mutex()
        .lock()
        .unwrap()
        .add_and_save(workspace.clone(), &state.storage().registry_path)
        .unwrap();
    // Only this test process may decide the idle verdict, never the host's.
    #[cfg(target_os = "linux")]
    {
        let table = temp.path().join("process-table");
        fs::create_dir(&table).unwrap();
        let pid = std::process::id().to_string();
        std::os::unix::fs::symlink(Path::new("/proc").join(&pid), table.join(pid)).unwrap();
        workspace_native_resume::use_process_table(temp.path(), &table);
    }
    (temp, state, workspace, source)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
    String::from_utf8(out.stdout).unwrap()
}

fn linked_worktree(repo: &Path, worktree: &Path, branch: &str) {
    fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-q"]);
    fs::write(repo.join("tracked.txt"), "original").unwrap();
    git(repo, &["add", "tracked.txt"]);
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "initial",
        ],
    );
    git(
        repo,
        &["worktree", "add", "-qb", branch, worktree.to_str().unwrap()],
    );
    fs::write(worktree.join("tracked.txt"), "staged edit").unwrap();
    git(worktree, &["add", "tracked.txt"]);
    fs::write(worktree.join("tracked.txt"), "dirty edit").unwrap();
}

#[tokio::test]
async fn relocation_boot_moves_stopped_workspace_and_repairs_links() {
    let (temp, state, workspace, source) = legacy_fixture();
    let root = &state.storage().workspaces_root;
    let occupied = root.join(&workspace.id);
    fs::create_dir_all(&occupied).unwrap();
    fs::write(occupied.join("other.txt"), "another workspace").unwrap();
    let reserved = root
        .canonicalize()
        .unwrap()
        .join(format!("{}-2", workspace.id));
    let mut other = Workspace::gateway_provisioned("reserved".into(), "Reserved".into(), 0);
    other.dir = reserved.to_str().unwrap().to_owned();
    other.autostart = false;
    state
        .registry_mutex()
        .lock()
        .unwrap()
        .add_and_save(other, &state.storage().registry_path)
        .unwrap();
    let external = temp.path().join("external-repo");
    for (repo, key) in [
        (source.join("inner-repo"), "inner"),
        (external.clone(), "outer"),
    ] {
        linked_worktree(&repo, &source.join(".lucidos/worktrees").join(key), key);
    }
    state.boot_all().await;
    let moved = Registry::load(&state.storage().registry_path)
        .unwrap()
        .get(&workspace.id)
        .unwrap()
        .clone();
    let target = root
        .canonicalize()
        .unwrap()
        .join(format!("{}-3", workspace.id));
    assert_eq!(moved.resolve_dir(state.app_data()), target);
    assert_eq!(moved.port, workspace.port);
    assert_eq!(moved.database_url, workspace.database_url);
    assert!(!source.exists());
    let record = lucidos_home::workspace_relocation::WorkspaceRelocation::load(&target)
        .unwrap()
        .unwrap();
    assert_eq!(
        record.rebase(&source.join("notes.txt")).unwrap(),
        Some(target.join("notes.txt"))
    );
    assert_eq!(
        fs::read_to_string(target.join("notes.txt")).unwrap(),
        "keep my notes"
    );
    assert_eq!(
        fs::read_to_string(occupied.join("other.txt")).unwrap(),
        "another workspace"
    );
    for (repo, key) in [(target.join("inner-repo"), "inner"), (external, "outer")] {
        let worktree = target.join(".lucidos/worktrees").join(key);
        assert_eq!(
            git(&worktree, &["status", "--porcelain"]),
            "MM tracked.txt\n"
        );
        assert_eq!(git(&worktree, &["show", ":tracked.txt"]), "staged edit");
        assert!(
            git(&repo, &["worktree", "list", "--porcelain"]).contains(worktree.to_str().unwrap())
        );
    }
}

struct StopsCluster {
    bin: PathBuf,
    lib: PathBuf,
    data: PathBuf,
}

impl Drop for StopsCluster {
    fn drop(&mut self) {
        postgres::stop_cluster_robustly(&self.bin, &self.lib, &self.data);
    }
}

#[tokio::test]
async fn gated_relocation_boot_starts_a_stopped_embedded_cluster() {
    let (Some(bin), Some(lib)) = (
        std::env::var_os("LUCIDOS_PG_BIN_DIR"),
        std::env::var_os("LUCIDOS_PG_LIB_DIR"),
    ) else {
        lucidos_gateway_base::diagnostic_log::test_notice(format_args!(
            "SKIP gated_relocation_boot_starts_a_stopped_embedded_cluster: no LUCIDOS_PG_BIN_DIR/LIB"
        ));
        return;
    };
    if !crate::private_child::in_private_child(
        module_path!(),
        "gated_relocation_boot_starts_a_stopped_embedded_cluster",
    ) {
        return;
    }
    let (bin, lib) = (PathBuf::from(bin), PathBuf::from(lib));
    let (_temp, mut state, workspace, source) = legacy_fixture();
    state.storage_mut().pg_backend = PgBackend::Embedded {
        bin: bin.clone(),
        lib: lib.clone(),
    };
    *state.storage().relocation_query.lock().unwrap() = None;
    let app_data = state.app_data().to_owned();
    let _cluster = StopsCluster {
        bin: bin.clone(),
        lib: lib.clone(),
        data: postgres::embedded_data_dir(&app_data),
    };
    postgres::ensure(
        &state.storage().pg_backend,
        &workspace.id,
        &source,
        &app_data,
        postgres::DatabaseStartup::Open { legacy_url: None },
    )
    .await
    .unwrap();
    postgres::cleanup_query_database(
        &state.storage().pg_backend,
        &app_data,
        &postgres::database_name(&workspace.id).unwrap(),
        "CREATE TABLE events (thread_id uuid, sequence bigint, event_type text, payload jsonb)",
    )
    .unwrap();
    postgres::stop_cluster_robustly(&bin, &lib, &postgres::embedded_data_dir(&app_data));

    state.boot_all().await;

    assert!(
        !source.exists(),
        "the folder stayed in private gateway data"
    );
    let moved = state
        .registry_mutex()
        .lock()
        .unwrap()
        .get(&workspace.id)
        .unwrap()
        .resolve_dir(&app_data);
    assert!(moved.join("notes.txt").is_file());
}

#[test]
fn relocation_candidates_name_only_legacy_or_journaled_workspaces() {
    let (_temp, state, workspace, _source) = legacy_fixture();
    let ids = |state: &GatewayState| {
        state
            .relocation_candidates()
            .into_iter()
            .map(|ws| ws.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&state), std::slice::from_ref(&workspace.id));
    let mut chosen = state.registry_mutex().lock().unwrap().clone();
    chosen.get_mut(&workspace.id).unwrap().dir = state
        .storage()
        .workspaces_root
        .join(&workspace.id)
        .to_str()
        .unwrap()
        .to_owned();
    *state.registry_mutex().lock().unwrap() = chosen;
    assert!(ids(&state).is_empty());
}

#[tokio::test]
async fn relocation_boot_does_not_move_a_live_owner_without_pid() {
    use lucidos_owner_lock::{engine, OwnerLock};
    for path_for in [engine::lock_path, engine::successor_lock_path] {
        let (_temp, state, workspace, source) = legacy_fixture();
        let lock = OwnerLock::acquire(&path_for(&source)).unwrap();
        assert!(!engine::pid_path(&source).exists());
        state.boot_all().await;
        assert_eq!(
            Registry::load(&state.storage().registry_path)
                .unwrap()
                .get(&workspace.id),
            Some(&workspace)
        );
        assert!(source.join("notes.txt").exists());
        drop(lock);
        state.boot_all().await;
        assert!(!source.exists());
    }
}

#[tokio::test]
async fn relocation_retries_before_starting_a_stopped_workspace() {
    let (temp, mut state, workspace, source) = legacy_fixture();
    // No process or database outside this fixture participates in the start.
    let missing = temp.path().join("missing-postgres");
    state.storage_mut().pg_backend = PgBackend::Embedded {
        bin: missing.clone(),
        lib: missing,
    };
    let lock = storage::require_lock(&lucidos_owner_lock::engine::lock_path(&source)).unwrap();
    state.boot_all().await;
    assert!(source.join("notes.txt").exists());
    drop(lock);

    state.lazy_start(&workspace.id).await;

    let target = state.storage().workspaces_root.join(&workspace.id);
    assert!(!source.exists());
    assert!(target.join("notes.txt").exists());
    assert!(target.join("data").is_dir(), "start used the moved binding");
}

#[tokio::test]
async fn relocation_boot_rolls_back_registry_save_failure() {
    let (_temp, state, workspace, source) = legacy_fixture();
    fs::remove_file(&state.storage().registry_path).unwrap();
    fs::create_dir(&state.storage().registry_path).unwrap();
    state.boot_all().await;
    assert_eq!(
        state.registry_mutex().lock().unwrap().get(&workspace.id),
        Some(&workspace)
    );
    assert_eq!(
        fs::read_to_string(source.join("notes.txt")).unwrap(),
        "keep my notes"
    );
    assert!(!state.storage().workspaces_root.join(&workspace.id).exists());
    assert!(!state.snapshot_restore_blocks(&workspace.id));
    fs::remove_dir(&state.storage().registry_path).unwrap();
    state
        .registry_mutex()
        .lock()
        .unwrap()
        .save(&state.storage().registry_path)
        .unwrap();
    state.boot_all().await;
    assert!(!source.exists());
}

fn prepare_intent(state: &GatewayState, workspace: &Workspace, source: &Path) -> MoveIntent {
    fs::create_dir_all(&state.storage().workspaces_root).unwrap();
    let intent = MoveIntent {
        source: source.canonicalize().unwrap(),
        recorded_source: source.to_path_buf(),
        target: state
            .storage()
            .workspaces_root
            .canonicalize()
            .unwrap()
            .join(&workspace.id),
        identity: folder_identity(source).unwrap(),
        provisioning: Provisioning::new(state.gateway_id()).unwrap(),
        native_reset: None,
    };
    save_intent(state.app_data(), &workspace.id, &intent).unwrap();
    intent
}

fn reload(temp: &tempfile::TempDir) -> GatewayState {
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    *state.registry_mutex().lock().unwrap() =
        Registry::load(&state.storage().registry_path).unwrap();
    state
}

#[tokio::test]
async fn relocation_boot_replays_intent_move_and_publication() {
    for step in 0..=2 {
        let (temp, state, workspace, source) = legacy_fixture();
        let intent = prepare_intent(&state, &workspace, &source);
        assert!(require_no_pending_moves(state.app_data()).is_err());
        if step >= 1 {
            rename_exclusive(&intent.source, &intent.target).unwrap();
        }
        if step >= 2 {
            intent
                .provisioning
                .write(&intent.target, state.gateway_id())
                .unwrap();
            let mut reg = state.registry_mutex().lock().unwrap();
            let updated = reg.get_mut(&workspace.id).unwrap();
            updated.dir = intent.target.to_str().unwrap().to_owned();
            updated.cleanup.provisioning = Some(intent.provisioning.clone());
            reg.save(&state.storage().registry_path).unwrap();
        }
        drop(state);
        let state = reload(&temp);
        state.boot_all().await;
        let registry = Registry::load(&state.storage().registry_path).unwrap();
        let row = registry.get(&workspace.id).unwrap();
        assert_eq!(row.resolve_dir(state.app_data()), intent.target);
        assert_eq!(row.cleanup.provisioning, Some(intent.provisioning));
        assert!(!source.exists());
        assert_eq!(folder_identity(&intent.target).unwrap(), intent.identity);
        assert!(!state.snapshot_restore_blocks(&workspace.id));
        assert!(require_no_pending_moves(state.app_data()).is_ok());
    }
}

#[tokio::test]
async fn relocation_intent_replay_survives_device_id_change_after_reboot() {
    let (temp, state, workspace, source) = legacy_fixture();
    let mut intent = prepare_intent(&state, &workspace, &source);
    intent.identity.0 = intent.identity.0.wrapping_add(5);
    save_intent(state.app_data(), &workspace.id, &intent).unwrap();
    rename_exclusive(&intent.source, &intent.target).unwrap();
    drop(state);

    let state = reload(&temp);
    state.boot_all().await;
    let registry = Registry::load(&state.storage().registry_path).unwrap();
    let row = registry.get(&workspace.id).unwrap();
    assert_eq!(row.resolve_dir(state.app_data()), intent.target);
    assert!(require_no_pending_moves(state.app_data()).is_ok());
}

#[tokio::test]
async fn relocation_boot_blocks_ambiguous_replay_and_lazy_start() {
    let (temp, state, mut workspace, source) = legacy_fixture();
    let intent = prepare_intent(&state, &workspace, &source);
    rename_exclusive(&source, &intent.target).unwrap();
    fs::rename(&intent.target, temp.path().join("saved")).unwrap();
    fs::create_dir(&intent.target).unwrap();
    workspace.autostart = true;
    *state
        .registry_mutex()
        .lock()
        .unwrap()
        .get_mut(&workspace.id)
        .unwrap() = workspace.clone();
    state
        .registry_mutex()
        .lock()
        .unwrap()
        .save(&state.storage().registry_path)
        .unwrap();
    drop(state);
    let state = reload(&temp);
    state.boot_all().await;
    state.adopt_running_engines().await;
    state.lazy_start(&workspace.id).await;
    state
        .inner
        .handed_over
        .lock()
        .unwrap()
        .insert(workspace.id.clone());
    state.replace_unadopted_engine(&workspace.id).await;
    assert!(!state.still_handed_over(&workspace.id));
    assert!(state.snapshot_restore_blocks(&workspace.id));
    assert!(state.inner.stacks.lock().await.is_empty());
    assert!(!source.exists());
    assert!(intent.target.read_dir().unwrap().next().is_none());
    assert_eq!(
        Registry::load(&state.storage().registry_path)
            .unwrap()
            .get(&workspace.id),
        Some(&workspace)
    );
}

#[tokio::test]
async fn relocation_boot_leaves_legacy_pid_and_peer_registration_untouched() {
    let (temp, state, workspace, source) = legacy_fixture();
    let pid = lucidos_owner_lock::engine::pid_path(&source);
    fs::write(&pid, std::process::id().to_string()).unwrap();
    state.boot_all().await;
    assert!(source.join("notes.txt").exists());
    fs::remove_file(pid).unwrap();

    let peer = temp.path().join("peer/config/workspaces.json");
    let mut other = workspace.clone();
    other.id = "different-address".into();
    other.dir = source.to_string_lossy().into_owned();
    Registry {
        workspaces: vec![other],
        ..Registry::default()
    }
    .save(&peer)
    .unwrap();
    let operation = state.try_workspace_operation(&workspace.id).unwrap();
    assert!(state
        .relocate_workspace(&operation, &workspace, &[peer])
        .unwrap_err()
        .to_string()
        .contains("overlaps"));
    assert!(source.join("notes.txt").exists());
}

#[tokio::test]
async fn relocation_boot_refuses_symlinked_legacy_root_and_pending_snapshot() {
    let (temp, state, workspace, source) = legacy_fixture();
    let private_root = source.parent().unwrap();
    let external = temp.path().join("external");
    fs::rename(private_root, &external).unwrap();
    std::os::unix::fs::symlink(&external, private_root).unwrap();
    state.boot_all().await;
    assert_eq!(
        fs::read_to_string(source.join("notes.txt")).unwrap(),
        "keep my notes"
    );
    assert!(!state.storage().workspaces_root.join(&workspace.id).exists());
    fs::remove_file(private_root).unwrap();
    fs::rename(external, private_root).unwrap();

    let journal = state.snapshot_root(&workspace.id).unwrap().join("journal");
    fs::create_dir_all(&journal).unwrap();
    let restore_id = "00000000-0000-0000-0000-000000000001";
    fs::write(
        journal.join(format!("{restore_id}.json")),
        serde_json::to_vec(&serde_json::json!({
            "restore_id": restore_id,
            "workspace_id": workspace.id,
            "phase": "needs-attention",
            "updated_at": chrono::Utc::now(),
        }))
        .unwrap(),
    )
    .unwrap();
    state.boot_all().await;
    assert!(source.join("notes.txt").is_file());
    assert!(!state.storage().workspaces_root.join(&workspace.id).exists());
    assert!(state.snapshot_restore_blocks(&workspace.id));
}

const NATIVE_THREAD: &str = "411c621a-28bc-4781-a9e8-61c288c5b758";
const NATIVE_SESSION: &str = "270462de-34f0-4b73-8bc5-ad2237029451";

fn transcript(profile: &Path, cwd: &Path) -> PathBuf {
    profile
        .join("projects")
        .join(lucidos_home::claude_transcript::project_key(cwd))
        .join(format!("{NATIVE_SESSION}.jsonl"))
}

fn native_fixture(profile: &Path, worktree: &Path) -> (PathBuf, String, String) {
    use std::os::unix::fs::PermissionsExt;
    let cwd = worktree.join("data/apps/notes");
    fs::create_dir_all(&cwd).unwrap();
    let old = transcript(profile, &cwd);
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    let bytes = format!(
        "{}\n",
        serde_json::json!({
            "type": "user", "cwd": cwd, "sessionId": NATIVE_SESSION, "isSidechain": false,
            "message": {"role": "user", "content": "Keep this synthetic conversation"},
        })
    );
    fs::write(&old, &bytes).unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o600)).unwrap();
    let rows = serde_json::json!([{
        "thread_id": NATIVE_THREAD, "session_id": NATIVE_SESSION, "sequence": 42,
        "pin_sequence": 41, "profile": profile, "explicit": true, "bound_profile": profile,
        "worktree": worktree, "app_id": "notes", "exact_cwd": false,
    }]);
    (old, bytes, rows.to_string())
}

fn relocated_transcript(state: &GatewayState, ws: &Workspace, profile: &Path) -> PathBuf {
    transcript(
        profile,
        &state
            .storage()
            .workspaces_root
            .canonicalize()
            .unwrap()
            .join(&ws.id)
            .join(".lucidos/worktrees/thread-411c621a/data/apps/notes"),
    )
}

fn relocation_record(
    state: &GatewayState,
    ws: &Workspace,
    source: &Path,
) -> lucidos_home::workspace_relocation::WorkspaceRelocation {
    let target = state.storage().workspaces_root.join(&ws.id);
    assert!(target.is_dir() && !source.exists(), "the workspace moved");
    lucidos_home::workspace_relocation::WorkspaceRelocation::load(&target)
        .unwrap()
        .unwrap()
}

fn fresh_sessions_after_move(state: &GatewayState, ws: &Workspace, source: &Path) -> bool {
    relocation_record(state, ws, source).starts_fresh(NATIVE_THREAD, NATIVE_SESSION)
}

fn sleep_in(cwd: &Path) -> tokio::process::Child {
    tokio::process::Command::new("sleep")
        .arg("60")
        .current_dir(cwd)
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

#[cfg(target_os = "linux")]
fn observe_child(temp: &tempfile::TempDir, child: &tokio::process::Child) {
    let pid = child.id().unwrap().to_string();
    std::os::unix::fs::symlink(
        Path::new("/proc").join(&pid),
        temp.path().join("process-table").join(&pid),
    )
    .unwrap();
}

#[tokio::test]
async fn relocation_ignores_an_unrelated_app_process() {
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account-one");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (_, bytes, rows) = native_fixture(&profile, &worktree);
    let unrelated = source.join("data/apps/example");
    fs::create_dir_all(&unrelated).unwrap();
    let mut child = sleep_in(&unrelated);
    #[cfg(target_os = "linux")]
    observe_child(&temp, &child);
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    state.boot_all().await;
    assert!(!fresh_sessions_after_move(&state, &ws, &source));
    assert_eq!(
        fs::read_to_string(relocated_transcript(&state, &ws, &profile)).unwrap(),
        bytes
    );
    assert!(child.try_wait().unwrap().is_none());
    child.kill().await.unwrap();
}

#[tokio::test]
async fn relocation_moves_a_live_worktree_session_as_fresh() {
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account-one");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, bytes, rows) = native_fixture(&profile, &worktree);
    let mut child = sleep_in(&worktree.join("data/apps/notes"));
    #[cfg(target_os = "linux")]
    observe_child(&temp, &child);
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    state.boot_all().await;
    assert!(fresh_sessions_after_move(&state, &ws, &source));
    assert!(!relocated_transcript(&state, &ws, &profile).exists());
    assert_eq!(fs::read_to_string(original).unwrap(), bytes);
    child.kill().await.unwrap();
}

#[tokio::test]
async fn relocation_boot_needs_the_database_then_reuses_an_identical_copy() {
    use std::os::unix::fs::PermissionsExt;
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account-one");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, bytes, rows) = native_fixture(&profile, &worktree);
    fs::create_dir_all(&state.storage().workspaces_root).unwrap();
    let relocated = relocated_transcript(&state, &ws, &profile);
    let auth = profile.join("credentials.json");
    fs::write(&auth, "not a transcript").unwrap();

    set_native_query(&state, |_, _| Err("fixture database offline".into()));
    state.boot_all().await;
    assert!(source.is_dir() && !state.storage().workspaces_root.join(&ws.id).exists());

    set_native_query(&state, move |database, sql| {
        assert_eq!(database, "lucidos_notes");
        assert!(sql.contains("CodingAgentSettingsChanged"));
        Ok(rows.clone())
    });
    // An identical copy left by an interrupted attempt is reusable.
    fs::create_dir_all(relocated.parent().unwrap()).unwrap();
    fs::write(&relocated, &bytes).unwrap();
    fs::set_permissions(&relocated, fs::Permissions::from_mode(0o600)).unwrap();
    state.boot_all().await;
    assert!(!fresh_sessions_after_move(&state, &ws, &source));
    for path in [&original, &relocated] {
        assert_eq!(fs::read_to_string(path).unwrap(), bytes);
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(
        fs::read_dir(relocated.parent().unwrap()).unwrap().count(),
        1
    );
    assert_eq!(fs::read_to_string(auth).unwrap(), "not a transcript");
}

// A directory in place of the cwd link makes the task unreadable, like a live
// process that hides its cwd.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn relocation_is_judged_by_its_own_process_table_alone() {
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account-one");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, bytes, rows) = native_fixture(&profile, &worktree);
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    // The table already links our own pid, so the hidden task takes another.
    let hidden = (std::process::id() + 1).to_string();
    let process = temp.path().join("process-table").join(&hidden);
    let task = process.join("task").join(&hidden);
    fs::create_dir_all(task.join("cwd")).unwrap();
    fs::write(
        task.join("stat"),
        format!("{hidden} (hidden) S 1 1 1 0 -1 0\n"),
    )
    .unwrap();
    // A live hidden task still shows an empty cmdline, which proves nothing.
    fs::write(task.join("cmdline"), "").unwrap();
    state.boot_all().await;
    assert!(fresh_sessions_after_move(&state, &ws, &source));
    assert!(!relocated_transcript(&state, &ws, &profile).exists());
    assert_eq!(fs::read_to_string(original).unwrap(), bytes);
}

#[tokio::test]
async fn relocation_moves_unprovable_sessions_as_fresh_and_keeps_every_file() {
    use std::os::unix::fs::PermissionsExt;
    type Breakage = fn(&Path, &Path, &mut serde_json::Value, &str);
    let cases: [(&str, Breakage); 6] = [
        ("missing transcript", |_, original, _, _| {
            fs::remove_file(original).unwrap()
        }),
        ("unpinned profile", |_, _, rows, _| {
            rows[0]["profile"] = serde_json::Value::Null;
            rows[0]["pin_sequence"] = serde_json::Value::Null;
        }),
        ("group-writable profile", |profile, _, _, _| {
            fs::set_permissions(profile, fs::Permissions::from_mode(0o775)).unwrap()
        }),
        ("another profile", |profile, _, rows, _| {
            rows[0]["bound_profile"] = serde_json::json!(profile.with_file_name("account-two"));
        }),
        ("another session", |_, original, _, bytes| {
            let wrong = bytes.replace(NATIVE_SESSION, "cec52681-4087-4b0b-9edc-36b86e207deb");
            fs::write(original, wrong).unwrap();
        }),
        ("unrecognized transcript", |_, original, _, _| {
            fs::write(original, "unrecognized transcript").unwrap()
        }),
    ];
    for (case, breakage) in cases {
        let (temp, state, ws, source) = legacy_fixture();
        let profile = temp.path().canonicalize().unwrap().join("account");
        let worktree = source.join(".lucidos/worktrees/thread-411c621a");
        let (original, bytes, rows) = native_fixture(&profile, &worktree);
        let mut rows: serde_json::Value = serde_json::from_str(&rows).unwrap();
        breakage(&profile, &original, &mut rows, &bytes);
        let before = fs::read(&original).ok();
        set_native_query(&state, move |_, _| Ok(rows.to_string()));
        state.boot_all().await;
        assert!(fresh_sessions_after_move(&state, &ws, &source), "{case}");
        assert_eq!(fs::read(&original).ok(), before, "{case}: original kept");
        assert!(!profile.with_file_name("account-two").exists(), "{case}");
    }
}

#[tokio::test]
async fn relocation_moves_beside_a_foreign_destination_transcript() {
    use std::os::unix::fs::PermissionsExt;
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, bytes, rows) = native_fixture(&profile, &worktree);
    fs::create_dir_all(&state.storage().workspaces_root).unwrap();
    let relocated = relocated_transcript(&state, &ws, &profile);
    fs::create_dir_all(relocated.parent().unwrap()).unwrap();
    fs::write(&relocated, "different existing session").unwrap();
    fs::set_permissions(&relocated, fs::Permissions::from_mode(0o600)).unwrap();
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    state.boot_all().await;
    assert!(fresh_sessions_after_move(&state, &ws, &source));
    assert_eq!(
        fs::read_to_string(&relocated).unwrap(),
        "different existing session"
    );
    assert_eq!(fs::read_to_string(original).unwrap(), bytes);
}

#[tokio::test]
async fn relocation_replay_rederives_fresh_sessions_after_the_folder_moved() {
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, _, rows) = native_fixture(&profile, &worktree);
    fs::write(&original, "unrecognized transcript").unwrap();
    let intent = prepare_intent(&state, &ws, &source);
    rename_exclusive(&source, &intent.target).unwrap();
    let state = reload(&temp);
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    state.boot_all().await;
    assert!(!state.snapshot_restore_blocks(&ws.id));
    assert!(require_no_pending_moves(state.app_data()).is_ok());
    let relocation = lucidos_home::workspace_relocation::WorkspaceRelocation::load(&intent.target)
        .unwrap()
        .unwrap();
    assert!(relocation.starts_fresh(NATIVE_THREAD, NATIVE_SESSION));
    assert!(!relocation.starts_fresh(NATIVE_THREAD, "different-session"));
    assert_eq!(
        fs::read_to_string(original).unwrap(),
        "unrecognized transcript"
    );
}

#[tokio::test]
async fn relocation_replay_keeps_the_fresh_session_decision_after_rename() {
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account-one");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (_, _, rows) = native_fixture(&profile, &worktree);
    let mut intent = prepare_intent(&state, &ws, &source);
    intent.native_reset = Some(NativeReset {
        sessions: vec![(NATIVE_THREAD.to_owned(), NATIVE_SESSION.to_owned())],
    });
    save_intent(state.app_data(), &ws.id, &intent).unwrap();
    rename_exclusive(&source, &intent.target).unwrap();
    record_move(
        &intent.target,
        &intent.recorded_source,
        &intent.source,
        intent.identity,
        &intent.native_reset.unwrap().sessions,
    )
    .unwrap();
    let state = reload(&temp);
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    state.boot_all().await;
    assert!(require_no_pending_moves(state.app_data()).is_ok());
    assert!(fresh_sessions_after_move(&state, &ws, &source));
    assert!(!relocated_transcript(&state, &ws, &profile).exists());
}

#[tokio::test]
async fn relocation_moves_a_live_transcript_session_as_fresh() {
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account-one");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, bytes, rows) = native_fixture(&profile, &worktree);
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    let live = File::options().append(true).open(&original).unwrap();
    state.boot_all().await;
    assert!(fresh_sessions_after_move(&state, &ws, &source));
    assert!(!relocated_transcript(&state, &ws, &profile).exists());
    assert_eq!(fs::read_to_string(original).unwrap(), bytes);
    drop(live);
}

#[tokio::test]
async fn relocation_moves_when_only_one_copy_cannot_be_published() {
    use std::os::unix::fs::PermissionsExt;
    // Root can write into the read-only target, defeating this fixture.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    const HEALTHY_THREAD: &str = "411c621a-28bc-4781-a9e8-61c288c5b759";
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account-one");
    let healthy_profile = profile.with_file_name("account-two");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, bytes, failed) = native_fixture(&profile, &worktree);
    let (_, _, healthy) = native_fixture(&healthy_profile, &worktree);
    fs::create_dir_all(&state.storage().workspaces_root).unwrap();
    let destination = relocated_transcript(&state, &ws, &profile);
    let read_only = destination.parent().unwrap();
    fs::create_dir_all(read_only).unwrap();
    fs::set_permissions(read_only, fs::Permissions::from_mode(0o500)).unwrap();
    let [mut rows, healthy]: [Vec<serde_json::Value>; 2] =
        [failed, healthy].map(|json| serde_json::from_str(&json).unwrap());
    rows.extend(healthy);
    rows[1]["thread_id"] = serde_json::json!(HEALTHY_THREAD);
    let rows = serde_json::to_string(&rows).unwrap();
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    state.boot_all().await;
    fs::set_permissions(read_only, fs::Permissions::from_mode(0o700)).unwrap();
    let record = relocation_record(&state, &ws, &source);
    assert!(record.starts_fresh(NATIVE_THREAD, NATIVE_SESSION));
    assert!(!record.affected_thread(HEALTHY_THREAD));
    assert!(!destination.exists());
    assert_eq!(fs::read_to_string(original).unwrap(), bytes);
    assert_eq!(
        fs::read_to_string(relocated_transcript(&state, &ws, &healthy_profile)).unwrap(),
        bytes
    );
}

fn missing_thread(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

#[tokio::test]
async fn relocation_records_thousands_of_missing_transcripts() {
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account-one");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, _, fixture) = native_fixture(&profile, &worktree);
    fs::remove_file(original).unwrap();
    let [fixture]: [serde_json::Value; 1] = serde_json::from_str(&fixture).unwrap();
    let rows: Vec<_> = (0..5_000)
        .map(|n| {
            let mut row = fixture.clone();
            row["thread_id"] = serde_json::json!(missing_thread(n));
            row
        })
        .collect();
    let rows = serde_json::to_string(&rows).unwrap();
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    state.boot_all().await;
    let record = relocation_record(&state, &ws, &source);
    for n in 0..5_000 {
        assert!(record.starts_fresh(&missing_thread(n), NATIVE_SESSION));
    }
}

#[tokio::test]
async fn relocation_refuses_oversized_reset_evidence_before_renaming() {
    let (_temp, state, ws, source) = legacy_fixture();
    let rows = serde_json::json!([{
        "thread_id": NATIVE_THREAD, "session_id": "x".repeat(RECORD_LIMIT as usize),
        "sequence": 42, "exact_cwd": false,
    }])
    .to_string();
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    let operation = state.try_workspace_operation(&ws.id).unwrap();
    let error = state.relocate_workspace(&operation, &ws, &[]).unwrap_err();
    assert_eq!(
        error.to_string(),
        "too many Claude Code sessions to record as fresh"
    );
    assert!(source.is_dir() && !state.storage().workspaces_root.join(&ws.id).exists());
    assert!(require_no_pending_moves(state.app_data()).is_ok());
}

#[tokio::test]
async fn relocation_trash_keeps_original_folder_when_native_proof_fails_after_dump() {
    use lucidos_gateway_storage::trash::{Entry, Phase};
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_temp, state, workspace, source) = legacy_fixture();
    let (mut entry, root) = Entry::prepare(
        &state.app_data().join("deleted"),
        &workspace,
        source.clone(),
        |dump| Ok(fs::write(dump, "disposable dump")?),
    )
    .unwrap();
    entry.move_folder(&root).unwrap();
    entry.phase = Phase::DatabaseDropped;
    entry.save(&root).unwrap();
    let dump_restored = Arc::new(AtomicBool::new(false));
    let observed = dump_restored.clone();
    set_native_query(&state, move |_, _| {
        assert!(observed.load(Ordering::Acquire), "must query restored data");
        Err("cannot verify restored binding".into())
    });
    state
        .restore_trash_with(root.file_name().unwrap().to_str().unwrap(), move |_, _| {
            dump_restored.store(true, Ordering::Release);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(source.join("notes.txt")).unwrap(),
        "keep my notes"
    );
    assert_eq!(
        state.registry_mutex().lock().unwrap().get(&workspace.id),
        Some(&workspace)
    );
    assert!(!state.snapshot_restore_blocks(&workspace.id));
}

/// A restore from the old layout writes engine lock files into the entry
/// before it is recorded.
#[tokio::test]
async fn relocation_trash_restore_beside_an_unconfirmed_batch_never_warns() {
    use lucidos_gateway_storage::trash::{Entry, Phase};
    let (_temp, state, workspace, source) = legacy_fixture();
    let (mut entry, root) = Entry::prepare(
        &state.app_data().join("deleted"),
        &workspace,
        source.clone(),
        |dump| Ok(fs::write(dump, "test database")?),
    )
    .unwrap();
    entry.move_folder(&root).unwrap();
    entry.phase = Phase::Completed;
    entry.save(&root).unwrap();
    state
        .registry_mutex()
        .lock()
        .unwrap()
        .workspaces
        .retain(|ws| ws.id != workspace.id);
    lucidos_gateway_storage::trash_actions::freeze(state.app_data()).unwrap();
    std::thread::sleep(Duration::from_millis(30));
    let suspected = || {
        let rows = lucidos_gateway_storage::trash::list(state.app_data()).unwrap();
        (rows[0].status.clone(), rows[0].possibly_incomplete)
    };
    let name = root.file_name().unwrap().to_str().unwrap();
    set_native_query(&state, |_, _| Ok("[]".into()));
    fs::create_dir(&source).unwrap();
    assert!(state.restore_trash_with(name, |_, _| Ok(())).await.is_err());
    assert!(root.join("workspace/.lucidos/engine.lock").exists());
    assert_eq!(suspected(), ("completed".into(), false));
    fs::remove_dir(&source).unwrap();
    state.restore_trash_with(name, |_, _| Ok(())).await.unwrap();
    assert_eq!(suspected(), ("restored".into(), false));
}

fn set_native_query(
    state: &GatewayState,
    query: impl Fn(&str, &str) -> Result<String, BoxError> + Send + Sync + 'static,
) {
    *state.storage().relocation_query.lock().unwrap() = Some(Arc::new(query));
}

#[tokio::test]
async fn relocation_trash_recovers_to_shared_root_after_interruption() {
    use lucidos_gateway_storage::trash::{Entry, Phase};
    let (temp, state, workspace, source) = legacy_fixture();
    let external = temp.path().join("external-repo");
    let worktree = source.join(".lucidos/worktrees/notes");
    linked_worktree(&external, &worktree, "notes");
    let profile = temp.path().canonicalize().unwrap().join("account-one");
    let (transcript, bytes, rows) =
        native_fixture(&profile, &source.join(".lucidos/worktrees/thread-411c621a"));
    let (mut entry, root) = Entry::prepare(
        &state.app_data().join("deleted"),
        &workspace,
        source.clone(),
        |dump| {
            fs::write(dump, "test database")?;
            Ok(())
        },
    )
    .unwrap();
    entry.move_folder(&root).unwrap();
    entry.phase = Phase::DatabaseDropped;
    entry.save(&root).unwrap();
    entry.prune_worktrees(&root).unwrap();
    let name = root.file_name().unwrap().to_str().unwrap();
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    let registry = state.storage().registry_path.clone();
    let saved = fs::read(&registry).unwrap();
    let blocked = registry.clone();
    state
        .restore_trash_with(name, move |_, _| {
            fs::remove_file(&blocked)?;
            Ok(fs::create_dir(&blocked)?)
        })
        .await
        .unwrap_err();
    fs::remove_dir(&registry).unwrap();
    fs::write(&registry, saved).unwrap();
    assert!(!source.exists());
    assert_eq!(
        fs::read_to_string(relocated_transcript(&state, &workspace, &profile)).unwrap(),
        bytes
    );
    fs::remove_file(transcript).unwrap();
    assert!(state.snapshot_restore_blocks(&workspace.id));
    assert!(require_no_pending_moves(state.app_data()).is_err());
    let target = state
        .storage()
        .workspaces_root
        .canonicalize()
        .unwrap()
        .join(&workspace.id);
    assert_eq!(
        fs::read_to_string(target.join("notes.txt")).unwrap(),
        "keep my notes"
    );
    drop(state);
    let state = reload(&temp);
    state.boot_all().await;
    assert!(state.snapshot_restore_blocks(&workspace.id));
    set_native_query(&state, |_, _| Err("fixture database offline".into()));
    state
        .restore_trash_with(name, |_, dump| {
            assert_eq!(fs::read_to_string(dump)?, "test database");
            Ok(())
        })
        .await
        .unwrap();
    let moved = Registry::load(&state.storage().registry_path)
        .unwrap()
        .get(&workspace.id)
        .unwrap()
        .clone();
    assert_eq!(moved.resolve_dir(state.app_data()), target);
    assert!(!state.snapshot_restore_blocks(&workspace.id));
    assert!(require_no_pending_moves(state.app_data()).is_ok());
    let record = lucidos_home::workspace_relocation::WorkspaceRelocation::load(&target)
        .unwrap()
        .unwrap();
    assert_eq!(
        record.rebase(&worktree).unwrap(),
        Some(target.join(".lucidos/worktrees/notes"))
    );
    assert_eq!(
        git(
            &target.join(".lucidos/worktrees/notes"),
            &["status", "--porcelain"]
        ),
        "MM tracked.txt\n"
    );
}

/// The repository goes away before the delete, or while the workspace is in
/// Trash. The second case also resumes a restore that already failed once.
#[tokio::test]
async fn relocation_trash_restores_a_worktree_whose_repository_is_gone() {
    use lucidos_gateway_storage::trash::{Entry, Phase};
    for gone_before_delete in [true, false] {
        let (temp, state, workspace, source) = legacy_fixture();
        let external = temp.path().join("external-repo");
        linked_worktree(
            &external,
            &source.join(".lucidos/worktrees/thread-notes"),
            "notes",
        );
        if gone_before_delete {
            fs::remove_dir_all(&external).unwrap();
        }
        let (mut entry, root) = Entry::prepare(
            &state.app_data().join("deleted"),
            &workspace,
            source.clone(),
            |dump| Ok(fs::write(dump, "test database")?),
        )
        .unwrap();
        entry.move_folder(&root).unwrap();
        entry.phase = Phase::DatabaseDropped;
        entry.save(&root).unwrap();
        entry.prune_worktrees(&root).unwrap();
        let name = root.file_name().unwrap().to_str().unwrap();
        if gone_before_delete {
            let rows = lucidos_gateway_storage::trash::list(state.app_data()).unwrap();
            let warning = rows[0].warning.as_deref().unwrap();
            assert!(warning.contains(external.to_str().unwrap()), "{warning}");
        } else {
            assert!(state
                .restore_trash_with(name, |_, _| Err("interrupted".into()))
                .await
                .is_err());
            fs::remove_dir_all(&external).unwrap();
        }
        set_native_query(&state, |_, _| Ok("[]".into()));
        state.restore_trash_with(name, |_, _| Ok(())).await.unwrap();
        let target = state
            .storage()
            .workspaces_root
            .canonicalize()
            .unwrap()
            .join(&workspace.id);
        let recovered = target.join(".lucidos/recovered-worktrees/thread-notes");
        assert_eq!(
            fs::read_to_string(recovered.join("tracked.txt")).unwrap(),
            "dirty edit"
        );
        assert_eq!(
            recovered
                .join("lucidos-git-record/index-objects.pack")
                .is_file(),
            !gone_before_delete
        );
        assert!(!target.join(".lucidos/worktrees/thread-notes").exists());
        assert!(!state.snapshot_restore_blocks(&workspace.id));
        let rows = lucidos_gateway_storage::trash::list(state.app_data()).unwrap();
        let warning = rows[0].warning.as_deref().unwrap();
        assert!(warning.contains(recovered.to_str().unwrap()), "{warning}");
    }
}

async fn relocation_row(state: &GatewayState, id: &str) -> crate::stack::WorkspaceStatus {
    let rows = state.list_status().await;
    rows.into_iter().find(|row| row.id == id).unwrap()
}

#[tokio::test]
async fn relocation_retry_moves_a_stopped_workspace_and_reports_the_skip() {
    let (_temp, state, workspace, source) = legacy_fixture();
    set_native_query(&state, |_, _| Err("fixture database offline".into()));
    let error = state
        .retry_workspace_relocation(&workspace.id)
        .await
        .unwrap_err();
    assert!(error.message().contains("managed database unavailable"));
    assert!(source.is_dir());
    let row = relocation_row(&state, &workspace.id).await;
    assert!(row.relocation_pending);
    assert_eq!(
        row.relocation_skipped.as_deref(),
        Some("managed database unavailable for Claude Code verification")
    );

    set_native_query(&state, |_, _| Ok("[]".into()));
    state
        .retry_workspace_relocation(&workspace.id)
        .await
        .unwrap();
    assert!(!source.exists());
    let row = relocation_row(&state, &workspace.id).await;
    assert!(!row.relocation_pending);
    assert_eq!(row.relocation_skipped, None);
    assert!(state
        .retry_workspace_relocation(&workspace.id)
        .await
        .unwrap_err()
        .message()
        .contains("not awaiting relocation"));
}

#[tokio::test]
async fn a_dropped_retry_waiter_still_gets_the_badge_notice() {
    let (_temp, state, workspace, source) = legacy_fixture();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (entered_tx, release_rx) = (Mutex::new(entered_tx), Mutex::new(release_rx));
    set_native_query(&state, move |_, _| {
        entered_tx.lock().unwrap().send(()).unwrap();
        release_rx.lock().unwrap().recv().unwrap();
        Ok("[]".into())
    });
    let mut badge = state.badge_events().subscribe();
    let waiter = tokio::spawn({
        let state = state.clone();
        let id = workspace.id.clone();
        async move { state.retry_workspace_relocation(&id).await }
    });
    tokio::task::spawn_blocking(move || entered_rx.recv().unwrap())
        .await
        .unwrap();
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(30), badge.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!source.exists());
}

#[tokio::test]
async fn relocation_skip_is_not_reported_once_the_workspace_needs_no_move() {
    let (_temp, state, workspace, _source) = legacy_fixture();
    set_native_query(&state, |_, _| Err("fixture database offline".into()));
    state
        .retry_workspace_relocation(&workspace.id)
        .await
        .unwrap_err();
    assert!(relocation_row(&state, &workspace.id)
        .await
        .relocation_skipped
        .is_some());

    let mut registry = state.registry_mutex().lock().unwrap().clone();
    registry.get_mut(&workspace.id).unwrap().dir = state
        .storage()
        .workspaces_root
        .join(&workspace.id)
        .to_str()
        .unwrap()
        .to_owned();
    *state.registry_mutex().lock().unwrap() = registry;
    let row = relocation_row(&state, &workspace.id).await;
    assert!(!row.relocation_pending);
    assert_eq!(row.relocation_skipped, None);
}

fn without_postgres(temp: &tempfile::TempDir, state: &mut GatewayState) {
    // No process or database outside this fixture participates in the start.
    let missing = temp.path().join("missing-postgres");
    state.storage_mut().pg_backend = PgBackend::Embedded {
        bin: missing.clone(),
        lib: missing,
    };
}

#[tokio::test]
async fn relocation_restart_moves_a_running_legacy_workspace_and_its_stack() {
    let (temp, mut state, workspace, source) = legacy_fixture();
    without_postgres(&temp, &mut state);
    state
        .install_stack(
            &workspace.id,
            StackRuntime {
                ws: workspace.clone(),
                resolved_dir: source.clone(),
                pg: PgHandle::External,
                engine: None,
                keeper: EngineKeeper::External,
                health: Health::Healthy,
                restart_attempts: 0,
                health_misses: 0,
                last_spawn: None,
                last_error: None,
                last_unread: None,
                last_successful_backup: None,
                row_subscription: crate::row_subscription::RowSubscription::live_for_test(),
            },
        )
        .await;
    assert!(state
        .retry_workspace_relocation(&workspace.id)
        .await
        .unwrap_err()
        .message()
        .contains("next restart"));
    assert!(
        relocation_row(&state, &workspace.id)
            .await
            .relocation_pending
    );

    state.restart_workspace(&workspace.id, None).await.unwrap();

    let moved = state
        .registry_mutex()
        .lock()
        .unwrap()
        .get(&workspace.id)
        .cloned()
        .unwrap();
    let target = moved.resolve_dir(state.app_data());
    assert!(!source.exists());
    assert!(target.join("notes.txt").is_file());
    let stack = state.stack_for_test(&workspace.id).await;
    let stack = stack.lock().await;
    assert_eq!(stack.resolved_dir, target);
    assert_eq!(stack.ws, moved);
    assert_eq!(
        state.inner.routes.read().unwrap().get(&workspace.id),
        Some(&state.engine_address_of(&moved))
    );
}

#[tokio::test]
async fn relocation_hand_over_respawn_starts_from_the_moved_workspace() {
    let (temp, mut state, workspace, source) = legacy_fixture();
    without_postgres(&temp, &mut state);
    state
        .inner
        .handed_over
        .lock()
        .unwrap()
        .insert(workspace.id.clone());

    state.respawn_handed_over(&workspace.id).await;

    let target = state.storage().workspaces_root.join(&workspace.id);
    assert!(!source.exists());
    assert!(target.join("notes.txt").is_file());
    assert!(target.join("data").is_dir(), "start used the moved binding");
}

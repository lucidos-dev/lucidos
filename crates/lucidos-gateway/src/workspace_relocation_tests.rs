use super::*;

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
        .inner
        .registry
        .lock()
        .unwrap()
        .add_and_save(workspace.clone(), &state.inner.registry_path)
        .unwrap();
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
    let root = &state.inner.workspaces_root;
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
        .inner
        .registry
        .lock()
        .unwrap()
        .add_and_save(other, &state.inner.registry_path)
        .unwrap();
    let external = temp.path().join("external-repo");
    for (repo, key) in [
        (source.join("inner-repo"), "inner"),
        (external.clone(), "outer"),
    ] {
        linked_worktree(&repo, &source.join(".lucidos/worktrees").join(key), key);
    }
    state.boot_all().await;
    let moved = Registry::load(&state.inner.registry_path)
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

#[tokio::test]
async fn relocation_boot_does_not_move_a_live_owner_without_pid() {
    use lucidos_owner_lock::{engine, OwnerLock};
    for path_for in [engine::lock_path, engine::successor_lock_path] {
        let (_temp, state, workspace, source) = legacy_fixture();
        let lock = OwnerLock::acquire(&path_for(&source)).unwrap();
        assert!(!engine::pid_path(&source).exists());
        state.boot_all().await;
        assert_eq!(
            Registry::load(&state.inner.registry_path)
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
    Arc::get_mut(&mut state.inner).unwrap().pg_backend = PgBackend::Embedded {
        bin: missing.clone(),
        lib: missing,
    };
    let lock = storage::require_lock(&lucidos_owner_lock::engine::lock_path(&source)).unwrap();
    state.boot_all().await;
    assert!(source.join("notes.txt").exists());
    drop(lock);

    state.lazy_start(&workspace.id).await;

    let target = state.inner.workspaces_root.join(&workspace.id);
    assert!(!source.exists());
    assert!(target.join("notes.txt").exists());
    assert!(target.join("data").is_dir(), "start used the moved binding");
}

#[tokio::test]
async fn relocation_boot_rolls_back_registry_save_failure() {
    let (_temp, state, workspace, source) = legacy_fixture();
    fs::remove_file(&state.inner.registry_path).unwrap();
    fs::create_dir(&state.inner.registry_path).unwrap();
    state.boot_all().await;
    assert_eq!(
        state.inner.registry.lock().unwrap().get(&workspace.id),
        Some(&workspace)
    );
    assert_eq!(
        fs::read_to_string(source.join("notes.txt")).unwrap(),
        "keep my notes"
    );
    assert!(!state.inner.workspaces_root.join(&workspace.id).exists());
    assert!(!state.snapshot_restore_blocks(&workspace.id));
    fs::remove_dir(&state.inner.registry_path).unwrap();
    state
        .inner
        .registry
        .lock()
        .unwrap()
        .save(&state.inner.registry_path)
        .unwrap();
    state.boot_all().await;
    assert!(!source.exists());
}

fn prepare_intent(state: &GatewayState, workspace: &Workspace, source: &Path) -> MoveIntent {
    fs::create_dir_all(&state.inner.workspaces_root).unwrap();
    let intent = MoveIntent {
        source: source.canonicalize().unwrap(),
        recorded_source: source.to_path_buf(),
        target: state
            .inner
            .workspaces_root
            .canonicalize()
            .unwrap()
            .join(&workspace.id),
        identity: folder_identity(source).unwrap(),
        provisioning: Provisioning::new(&state.inner.gateway_id).unwrap(),
        native_reset: None,
    };
    save_intent(state.app_data(), &workspace.id, &intent).unwrap();
    intent
}

fn reload(temp: &tempfile::TempDir) -> GatewayState {
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    *state.inner.registry.lock().unwrap() = Registry::load(&state.inner.registry_path).unwrap();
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
                .write(&intent.target, &state.inner.gateway_id)
                .unwrap();
            let mut reg = state.inner.registry.lock().unwrap();
            let updated = reg.get_mut(&workspace.id).unwrap();
            updated.dir = intent.target.to_str().unwrap().to_owned();
            updated.cleanup.provisioning = Some(intent.provisioning.clone());
            reg.save(&state.inner.registry_path).unwrap();
        }
        drop(state);
        let state = reload(&temp);
        state.boot_all().await;
        let registry = Registry::load(&state.inner.registry_path).unwrap();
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
async fn relocation_boot_blocks_ambiguous_replay_and_lazy_start() {
    let (temp, state, mut workspace, source) = legacy_fixture();
    let intent = prepare_intent(&state, &workspace, &source);
    rename_exclusive(&source, &intent.target).unwrap();
    fs::rename(&intent.target, temp.path().join("saved")).unwrap();
    fs::create_dir(&intent.target).unwrap();
    workspace.autostart = true;
    *state
        .inner
        .registry
        .lock()
        .unwrap()
        .get_mut(&workspace.id)
        .unwrap() = workspace.clone();
    state
        .inner
        .registry
        .lock()
        .unwrap()
        .save(&state.inner.registry_path)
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
        Registry::load(&state.inner.registry_path)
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
    assert!(state
        .relocate_workspace(&workspace, &[peer])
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
    assert!(!state.inner.workspaces_root.join(&workspace.id).exists());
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
    assert!(!state.inner.workspaces_root.join(&workspace.id).exists());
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

#[tokio::test]
async fn relocation_boot_requires_native_evidence_then_copies_in_pinned_profile() {
    use std::os::unix::fs::PermissionsExt;
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account-one");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, bytes, rows) = native_fixture(&profile, &worktree);
    let target = state.inner.workspaces_root.join(&ws.id);
    fs::create_dir_all(&state.inner.workspaces_root).unwrap();
    let relocated = transcript(
        &profile,
        &target
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join(&ws.id)
            .join(".lucidos/worktrees/thread-411c621a/data/apps/notes"),
    );
    let auth = profile.join("credentials.json");
    fs::write(&auth, "not a transcript").unwrap();

    set_native_query(&state, |_, _| Err("fixture database offline".into()));
    state.boot_all().await;
    assert!(source.is_dir() && !target.exists());

    set_native_query(&state, move |database, sql| {
        assert_eq!(database, "lucidos_notes");
        assert!(sql.contains("CodingAgentSettingsChanged"));
        Ok(rows.clone())
    });
    fs::create_dir_all(relocated.parent().unwrap()).unwrap();
    fs::write(&relocated, "different existing session").unwrap();
    fs::set_permissions(&relocated, fs::Permissions::from_mode(0o600)).unwrap();
    state.boot_all().await;
    assert!(source.is_dir() && !target.exists());
    assert_eq!(
        fs::read_to_string(&relocated).unwrap(),
        "different existing session"
    );

    // An identical copy left by an interrupted attempt is reusable.
    fs::write(&relocated, &bytes).unwrap();
    state.boot_all().await;
    assert!(target.is_dir() && !source.exists());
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

#[tokio::test]
async fn owner_recovery_binds_consent_to_device_workspace_and_affected_rows() {
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, _, rows) = native_fixture(&profile, &worktree);
    fs::write(&original, "unrecognized transcript").unwrap();
    let answer = Arc::new(Mutex::new(rows));
    let fixture = Arc::clone(&answer);
    set_native_query(&state, move |_, _| Ok(fixture.lock().unwrap().clone()));

    let owner = "owner-device";
    let RelocationReview {
        threads,
        confirmation,
        ..
    } = state.review_relocation(&ws.id, owner).await.unwrap();
    assert_eq!(
        threads
            .iter()
            .map(|t| t.thread_id.as_str())
            .collect::<Vec<_>>(),
        [NATIVE_THREAD]
    );
    let confirmation = confirmation.unwrap();
    let writer = File::options().append(true).open(&original).unwrap();
    assert!(state
        .confirm_relocation(&ws.id, owner, Some(confirmation.clone()))
        .await
        .is_err());
    drop(writer);
    assert!(state
        .confirm_relocation(&ws.id, "different-device", Some(confirmation.clone()))
        .await
        .is_err());
    {
        let mut answer = answer.lock().unwrap();
        let mut rows: serde_json::Value = serde_json::from_str(&answer).unwrap();
        rows[0]["sequence"] = 43.into();
        *answer = rows.to_string();
    }
    assert!(state
        .confirm_relocation(&ws.id, owner, Some(confirmation))
        .await
        .is_err());
    assert!(source.is_dir());

    let confirmation = state
        .review_relocation(&ws.id, owner)
        .await
        .unwrap()
        .confirmation
        .unwrap();
    state
        .confirm_relocation(&ws.id, owner, Some(confirmation))
        .await
        .unwrap();
    let target = state.inner.workspaces_root.join(&ws.id);
    let relocation = lucidos_home::workspace_relocation::WorkspaceRelocation::load(&target)
        .unwrap()
        .unwrap();
    assert!(relocation.starts_fresh(NATIVE_THREAD, NATIVE_SESSION));
    assert!(!relocation.starts_fresh(NATIVE_THREAD, "different-session"));
    assert!(!source.exists());
    assert_eq!(
        fs::read_to_string(original).unwrap(),
        "unrecognized transcript"
    );
}

#[tokio::test]
async fn relocation_replays_only_the_acknowledged_native_bindings() {
    let (temp, state, ws, source) = legacy_fixture();
    let profile = temp.path().canonicalize().unwrap().join("account");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, _, rows) = native_fixture(&profile, &worktree);
    fs::write(&original, "unrecognized transcript").unwrap();
    let mut intent = prepare_intent(&state, &ws, &source);
    let paths = workspace_native_resume::MovePaths {
        recorded_source: &intent.recorded_source,
        source: &intent.source,
        present: &intent.source,
        target: &intent.target,
    };
    let bindings = serde_json::from_str::<Vec<_>>(&rows).unwrap();
    let affected = workspace_native_resume::assess(&bindings, &paths).unwrap();
    intent.native_reset = Some(native_reset(&intent, &affected).unwrap());
    save_intent(state.app_data(), &ws.id, &intent).unwrap();
    rename_exclusive(&source, &intent.target).unwrap();
    let state = reload(&temp);
    let mut changed: serde_json::Value = serde_json::from_str(&rows).unwrap();
    changed[0]["sequence"] = 43.into();
    set_native_query(&state, move |_, _| Ok(changed.to_string()));
    state.boot_all().await;
    assert!(state.snapshot_restore_blocks(&ws.id));
    assert!(intent.target.join("notes.txt").is_file());
    assert!(!source.exists());
    set_native_query(&state, move |_, _| Ok(rows.clone()));
    state.boot_all().await;
    assert!(!state.snapshot_restore_blocks(&ws.id));
    let relocation = lucidos_home::workspace_relocation::WorkspaceRelocation::load(&intent.target)
        .unwrap()
        .unwrap();
    assert!(relocation.starts_fresh(NATIVE_THREAD, NATIVE_SESSION));
}

#[tokio::test]
async fn relocation_refuses_wrong_profile_session_and_live_transcript_then_prepares_copy() {
    use std::os::unix::fs::PermissionsExt;
    let (temp, state, ws, source) = legacy_fixture();
    let temp = temp.path().canonicalize().unwrap();
    let profile = temp.join("account-one");
    let worktree = source.join(".lucidos/worktrees/thread-411c621a");
    let (original, bytes, rows) = native_fixture(&profile, &worktree);
    let target = state.inner.workspaces_root.join(&ws.id);
    let bad_profile = temp.join("account-two");
    let mut other: serde_json::Value = serde_json::from_str(&rows).unwrap();
    other[0]["bound_profile"] = serde_json::json!(bad_profile);
    set_native_query(&state, move |_, _| Ok(other.to_string()));
    state.boot_all().await;
    assert!(source.is_dir() && !target.exists());
    assert!(!bad_profile.exists());

    set_native_query(&state, move |_, _| Ok(rows.clone()));
    let wrong = bytes.replace(NATIVE_SESSION, "cec52681-4087-4b0b-9edc-36b86e207deb");
    fs::write(&original, &wrong).unwrap();
    state.boot_all().await;
    assert!(source.is_dir() && !target.exists());
    assert_eq!(fs::read_to_string(&original).unwrap(), wrong);

    fs::write(&original, &bytes).unwrap();
    let live = File::options().append(true).open(&original).unwrap();
    state.boot_all().await;
    assert!(source.is_dir() && !target.exists());
    drop(live);
    state.boot_all().await;
    let copied = transcript(
        &profile,
        &target
            .canonicalize()
            .unwrap()
            .join(".lucidos/worktrees/thread-411c621a/data/apps/notes"),
    );
    assert!(!source.exists());
    assert_eq!(fs::read_to_string(&copied).unwrap(), bytes);
    assert_eq!(
        fs::metadata(copied).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::read_to_string(original).unwrap(), bytes);
}

#[tokio::test]
async fn relocation_trash_keeps_original_folder_when_native_proof_fails_after_dump() {
    use crate::trash::{Entry, Phase};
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
        state.inner.registry.lock().unwrap().get(&workspace.id),
        Some(&workspace)
    );
    assert!(!state.snapshot_restore_blocks(&workspace.id));
}

fn set_native_query(
    state: &GatewayState,
    query: impl Fn(&str, &str) -> Result<String, BoxError> + Send + Sync + 'static,
) {
    *state.inner.relocation_query.lock().unwrap() = Some(Arc::new(query));
}

#[tokio::test]
async fn relocation_trash_recovers_to_shared_root_after_interruption() {
    use crate::trash::{Entry, Phase};
    let (temp, state, workspace, source) = legacy_fixture();
    let external = temp.path().join("external-repo");
    let worktree = source.join(".lucidos/worktrees/notes");
    linked_worktree(&external, &worktree, "notes");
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
    let crash_root = root.clone();
    assert!(state
        .restore_trash_with(name, move |entry, _| {
            entry.recover_folder(&crash_root)?;
            Err("crash after folder restore".into())
        })
        .await
        .is_err());
    assert!(!source.exists());
    assert!(state.snapshot_restore_blocks(&workspace.id));
    assert!(require_no_pending_moves(state.app_data()).is_err());
    let target = state
        .inner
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
    assert!(state.restore_trash_with(name, |_, _| Ok(())).await.is_err());
    assert!(target.join("notes.txt").exists() && !source.exists());
    assert!(state.snapshot_restore_blocks(&workspace.id));
    set_native_query(&state, |_, _| Ok("[]".into()));
    state
        .restore_trash_with(name, |_, dump| {
            assert_eq!(fs::read_to_string(dump)?, "test database");
            Ok(())
        })
        .await
        .unwrap();
    let moved = Registry::load(&state.inner.registry_path)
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

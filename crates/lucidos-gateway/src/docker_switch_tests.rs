use super::snapshot_roundtrip_tests::FixturePostgres;
use super::*;
use lucidos_gateway_constants::database_marker as marker;
use std::os::unix::fs::PermissionsExt;

const PG_CONTAINER: &str = "LUCIDOS_GATEWAY_PG_CONTAINER";
const ELSEWHERE: &str = "This workspace's data is in another Docker";
const MISSING: &str = "This workspace's database is missing from Docker";
const REMOVE_ELSEWHERE: &str =
    "This workspace's data is in another Docker. Switch back to that Docker to remove it.";

/// Whether this host can run the two throwaway clusters. It never pulls.
fn docker_ready(test: &str) -> bool {
    let ready = std::process::Command::new("docker")
        .args(["image", "inspect", postgres::PG_IMAGE])
        .output()
        .is_ok_and(|out| out.status.success());
    if !ready {
        lucidos_gateway_base::diagnostic_log::test_notice(format_args!(
            "SKIP {test}: no Docker daemon with {}",
            postgres::PG_IMAGE
        ));
    }
    ready
}

macro_rules! two_dockers {
    ($name:literal) => {{
        if !docker_ready($name) || !crate::private_child::in_private_child(module_path!(), $name) {
            return;
        }
        TwoDockers::start().await
    }};
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Docker {
    First,
    Second,
}

/// Two clusters that stand in for two Docker programs. The gateway reaches one
/// container name, and [`Self::switch`] gives that name to the other cluster,
/// as a switch between Docker programs does.
struct TwoDockers {
    names: [String; 2],
    active: String,
    current: std::cell::Cell<Docker>,
    _containers: [FixturePostgres; 2],
    root: tempfile::TempDir,
}

impl TwoDockers {
    async fn start() -> Self {
        let stem = format!(
            "docker-switch-{}",
            lucidos_local_token::mint_hex(8).unwrap()
        );
        let names = [format!("{stem}-first"), format!("{stem}-second")];
        let active = format!("{stem}-active");
        // Before any gateway call, so none can reach the host's own cluster.
        std::env::set_var(PG_CONTAINER, &active);
        lucidos_installs::docker_setup::saved_or_first().unwrap();
        let password =
            lucidos_local_token::ensure_named(lucidos_local_token::SHARED_PG_PASSWORD_FILE)
                .unwrap();
        let containers = [
            FixturePostgres::start(&names[0], &password).await.unwrap(),
            FixturePostgres::start(&names[1], &password).await.unwrap(),
        ];
        let root = tempfile::tempdir().unwrap();
        rename(&names[0], &active);
        Self {
            names,
            active,
            current: std::cell::Cell::new(Docker::First),
            _containers: containers,
            root,
        }
    }

    fn switch(&self, docker: Docker) {
        let current = self.current.get();
        if current != docker {
            rename(&self.active, &self.names[current as usize]);
            rename(&self.names[docker as usize], &self.active);
            self.current.set(docker);
        }
    }

    fn container(&self, docker: Docker) -> &str {
        if self.current.get() == docker {
            &self.active
        } else {
            &self.names[docker as usize]
        }
    }

    fn sql(&self, docker: Docker, database: &str, sql: &str) -> String {
        let out = std::process::Command::new("docker")
            .args(["exec", self.container(docker)])
            .args(["psql", "-X", "-v", "ON_ERROR_STOP=1", "-U"])
            .args([postgres::PG_USER, "-d", database, "-tAc", sql])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{sql}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn cluster(&self, docker: Docker) -> String {
        self.sql(
            docker,
            "postgres",
            "SELECT system_identifier FROM pg_control_system()",
        )
    }

    /// A database a started engine left behind, with one row to recognise it.
    fn migrated_database(&self, docker: Docker, database: &str, note: &str) {
        self.sql(
            docker,
            "postgres",
            &format!("CREATE DATABASE \"{database}\""),
        );
        self.sql(
            docker,
            database,
            &format!(
                "CREATE TABLE _sqlx_migrations (); CREATE TABLE kept AS SELECT '{note}' AS note"
            ),
        );
    }

    fn events_table(&self, docker: Docker, database: &str) {
        self.sql(
            docker,
            database,
            "CREATE TABLE events (thread_id uuid, sequence bigint, event_type text, payload jsonb, created timestamptz)",
        );
    }

    fn note(&self, docker: Docker, database: &str) -> String {
        self.sql(docker, database, "SELECT note FROM kept")
    }

    fn databases(&self, docker: Docker) -> String {
        self.sql(
            docker,
            "postgres",
            "SELECT string_agg(datname, ',' ORDER BY datname) FROM pg_database WHERE datname LIKE 'lucidos%'",
        )
    }

    fn state(&self) -> GatewayState {
        let mut state = GatewayState::for_tests_with_static_dir(Some(self.root.path().to_owned()));
        state.storage_mut().pg_backend = PgBackend::Docker {
            container: self.active.clone(),
        };
        let engine = state.engine_bin().to_path_buf();
        std::fs::create_dir_all(engine.parent().unwrap()).unwrap();
        std::fs::write(
            &engine,
            format!(
                "#!/bin/sh\necho \"${{1:-serve}}\" >> '{}'\nif [ \"$1\" = restore-archive ]; then\n\
                 exec docker exec \"${PG_CONTAINER}\" psql -X -v ON_ERROR_STOP=1 -U {} -d \"${{DATABASE_URL##*/}}\" \
                 -c \"CREATE TABLE _sqlx_migrations (); CREATE TABLE kept AS SELECT 'restored' AS note\" >/dev/null\nfi\n",
                self.launches().display(),
                postgres::PG_USER,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o700)).unwrap();
        state
    }

    fn launches(&self) -> PathBuf {
        self.root.path().join("launches")
    }
}

/// Each fixture removes its container by the name it started with.
impl Drop for TwoDockers {
    fn drop(&mut self) {
        let original = &self.names[self.current.get() as usize];
        let _ = std::process::Command::new("docker")
            .args(["rename", &self.active, original])
            .output();
    }
}

fn rename(from: &str, to: &str) {
    let out = std::process::Command::new("docker")
        .args(["rename", from, to])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "docker rename {from} {to}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn register(state: &GatewayState, id: &str) -> (Workspace, PathBuf) {
    let dir = state.storage().workspaces_root.join(id);
    std::fs::create_dir_all(dir.join("data")).unwrap();
    let mut ws = Workspace::gateway_provisioned(
        id.into(),
        id.into(),
        Registry::default().allocate_port().unwrap(),
    );
    ws.dir = dir.to_str().unwrap().to_owned();
    ws.autostart = false;
    state
        .registry_mutex()
        .lock()
        .unwrap()
        .add_and_save(ws.clone(), &state.storage().registry_path)
        .unwrap();
    (ws, dir)
}

/// Opens the workspace as a picker click does, and returns the stop message
/// when Lucidos refused its database.
async fn open(state: &GatewayState, id: &str) -> Option<String> {
    state.restart_workspace(id, None).await.unwrap();
    let status = state.list_status().await;
    let row = status.iter().find(|row| row.id == id).unwrap();
    let message = row.last_error.clone();
    if message.is_some() {
        assert_eq!(row.health, Health::Unhealthy, "{message:?}");
    }
    message
}

#[tokio::test]
async fn a_switched_docker_stops_the_workspace_until_the_first_one_is_back() {
    let dockers = two_dockers!("a_switched_docker_stops_the_workspace_until_the_first_one_is_back");
    let state = dockers.state();
    let (_ws, dir) = register(&state, "notes");
    let database = postgres::database_name("notes").unwrap();
    dockers.migrated_database(Docker::First, &database, "mine");
    let recorded = format!("{}/{database}", dockers.cluster(Docker::First));
    marker::write(&dir, &recorded).unwrap();
    assert_eq!(open(&state, "notes").await, None);

    dockers.switch(Docker::Second);
    let stopped = open(&state, "notes").await.expect("an empty Docker stops");
    assert!(stopped.starts_with(ELSEWHERE), "{stopped}");
    assert!(
        stopped.contains(marker::path(&dir).to_str().unwrap()),
        "the way out names the file: {stopped}"
    );
    assert_eq!(dockers.databases(Docker::Second), "");

    dockers.migrated_database(Docker::Second, &database, "older");
    let stopped = open(&state, "notes").await.expect("an older one stops too");
    assert!(stopped.starts_with(ELSEWHERE), "{stopped}");
    assert_eq!(dockers.note(Docker::Second, &database), "older");

    dockers.switch(Docker::First);
    assert_eq!(
        open(&state, "notes").await,
        None,
        "going back needs no repair"
    );
    assert_eq!(marker::read(&dir).unwrap(), Some(recorded));

    dockers.switch(Docker::Second);
    std::fs::remove_file(marker::path(&dir)).unwrap();
    assert_eq!(open(&state, "notes").await, None, "the way out opens it");
}

#[tokio::test]
async fn a_database_missing_from_its_own_docker_is_never_created_again() {
    let dockers = two_dockers!("a_database_missing_from_its_own_docker_is_never_created_again");
    let state = dockers.state();
    let (_ws, dir) = register(&state, "notes");
    let database = postgres::database_name("notes").unwrap();
    let recorded = format!("{}/{database}", dockers.cluster(Docker::First));
    marker::write(&dir, &recorded).unwrap();
    let stopped = open(&state, "notes").await.expect("a missing one stops");
    assert!(stopped.starts_with(MISSING), "{stopped}");
    assert!(stopped.contains(marker::path(&dir).to_str().unwrap()));
    assert_eq!(dockers.databases(Docker::First), "");

    for bare in [None, Some(database.as_str()), Some("1/lucidos_elsewhere")] {
        match bare {
            Some(text) => marker::write(&dir, text).unwrap(),
            None => std::fs::remove_file(marker::path(&dir)).unwrap(),
        }
        assert_eq!(open(&state, "notes").await, None, "{bare:?} never stops");
    }
}

#[tokio::test]
async fn an_import_runs_once_and_records_its_docker() {
    let dockers = two_dockers!("an_import_runs_once_and_records_its_docker");
    let state = dockers.state();
    dockers.migrated_database(Docker::First, "lucidos", "legacy");
    let password =
        lucidos_local_token::ensure_named(lucidos_local_token::SHARED_PG_PASSWORD_FILE).unwrap();
    let port = std::process::Command::new("docker")
        .args(["port", dockers.container(Docker::First), "5432/tcp"])
        .output()
        .unwrap();
    let port = String::from_utf8(port.stdout).unwrap();
    let legacy = format!(
        "postgres://{}:{password}@{}/lucidos",
        postgres::PG_USER,
        port.lines().next().unwrap()
    );
    for (id, before) in [("fresh", None), ("named", Some("1/lucidos"))] {
        let (_ws, dir) = register(&state, id);
        state
            .registry_mutex()
            .lock()
            .unwrap()
            .get_mut(id)
            .unwrap()
            .database_url = Some(legacy.clone());
        if let Some(text) = before {
            marker::write(&dir, text).unwrap();
        }
        dockers.switch(Docker::First);
        assert_eq!(open(&state, id).await, None, "a pending import still runs");
        let database = postgres::database_name(id).unwrap();
        assert_eq!(dockers.note(Docker::First, &database), "legacy");
        assert_eq!(
            marker::read(&dir).unwrap(),
            Some(format!("{}/{database}", dockers.cluster(Docker::First)))
        );

        dockers.switch(Docker::Second);
        let stopped = open(&state, id).await.expect("no second import");
        assert!(stopped.starts_with(ELSEWHERE), "{stopped}");
        assert_eq!(dockers.databases(Docker::Second), "");
    }
}

#[tokio::test]
async fn a_restore_records_its_docker_before_any_engine_starts() {
    let dockers = two_dockers!("a_restore_records_its_docker_before_any_engine_starts");
    let state = dockers.state();
    let ws = Workspace::gateway_provisioned(
        "notes".into(),
        "Notes".into(),
        Registry::default().allocate_port().unwrap(),
    );
    let archive = dockers.root.path().join("archive.age");
    state.run_restore(ws, &archive, "unused").await.unwrap();
    let dir = state
        .registry_mutex()
        .lock()
        .unwrap()
        .get("notes")
        .unwrap()
        .resolve_dir(state.app_data());
    let database = postgres::database_name("notes").unwrap();
    assert_eq!(
        marker::read(&dir).unwrap(),
        Some(format!("{}/{database}", dockers.cluster(Docker::First)))
    );

    dockers.switch(Docker::Second);
    let stopped = open(&state, "notes").await.expect("restored data is known");
    assert!(stopped.starts_with(ELSEWHERE), "{stopped}");
    assert_eq!(dockers.databases(Docker::Second), "");
}

#[tokio::test]
async fn a_folder_never_moves_on_the_word_of_another_docker() {
    let dockers = two_dockers!("a_folder_never_moves_on_the_word_of_another_docker");
    let state = dockers.state();
    *state.storage().relocation_query.lock().unwrap() = None;
    let mut ws = Workspace::gateway_provisioned(
        "notes".into(),
        "Notes".into(),
        Registry::default().allocate_port().unwrap(),
    );
    ws.autostart = false;
    let source = ws.resolve_dir(state.app_data());
    std::fs::create_dir_all(source.join("data")).unwrap();
    state
        .registry_mutex()
        .lock()
        .unwrap()
        .add_and_save(ws, &state.storage().registry_path)
        .unwrap();
    let database = postgres::database_name("notes").unwrap();
    for docker in [Docker::First, Docker::Second] {
        dockers.migrated_database(docker, &database, "mine");
        dockers.events_table(docker, &database);
    }
    marker::write(
        &source,
        &format!("{}/{database}", dockers.cluster(Docker::First)),
    )
    .unwrap();

    dockers.switch(Docker::Second);
    let stopped = open(&state, "notes").await.expect("a mismatch stops");
    assert!(stopped.starts_with(ELSEWHERE), "{stopped}");
    assert!(source.is_dir(), "the folder moved");
    assert_eq!(
        std::fs::read_dir(state.app_data().join("workspace-relocations"))
            .map_or(0, |entries| entries.count()),
        0,
        "a move decision was saved"
    );

    dockers.switch(Docker::First);
    assert_eq!(open(&state, "notes").await, None);
    assert!(!source.exists(), "the next start tries the move again");
}

/// A registered workspace whose data is in the first Docker.
fn recorded_workspace(dockers: &TwoDockers, state: &GatewayState) -> (Workspace, PathBuf, String) {
    let (ws, dir) = register(state, "notes");
    let database = postgres::database_name("notes").unwrap();
    dockers.migrated_database(Docker::First, &database, "mine");
    dockers.events_table(Docker::First, &database);
    marker::write(
        &dir,
        &format!("{}/{database}", dockers.cluster(Docker::First)),
    )
    .unwrap();
    (ws, dir, database)
}

/// Removes the workspace as the picker does, and returns the refusal.
async fn remove(state: &GatewayState) -> Option<String> {
    let batch = match state.freeze_workspace_deletion(vec!["notes".into()]).await {
        Ok(batch) => batch,
        Err(e) => return Some(e.message().to_owned()),
    };
    let done = state
        .confirm_cleanup(&batch.id, &batch.phrase, "device")
        .await
        .unwrap();
    let result = &done.results[0];
    (result.status != "deleted").then(|| format!("{}: {:?}", result.status, result.detail))
}

/// Removes the workspace past its confirmation, and returns the refusal.
async fn remove_confirmed(state: &GatewayState, ws: &Workspace) -> String {
    let actor = lucidos_gateway_base::cleanup_audit::Actor::Device {
        device_id: "device".into(),
    };
    let audit =
        lucidos_gateway_base::cleanup_audit::Audit::begin(state.app_data(), &ws.id, actor).unwrap();
    state
        .delete_confirmed_workspace(ws, &audit)
        .await
        .unwrap_err()
        .to_string()
}

#[tokio::test]
async fn a_removal_never_touches_another_dockers_database() {
    let dockers = two_dockers!("a_removal_never_touches_another_dockers_database");
    let state = dockers.state();
    let (ws, dir, database) = recorded_workspace(&dockers, &state);

    dockers.switch(Docker::Second);
    for older in [false, true] {
        if older {
            dockers.migrated_database(Docker::Second, &database, "older");
            dockers.events_table(Docker::Second, &database);
        }
        let refusal = remove(&state).await.expect("another Docker refuses");
        assert_eq!(refusal, format!("notes: {REMOVE_ELSEWHERE}"));
        assert_eq!(remove_confirmed(&state, &ws).await, REMOVE_ELSEWHERE);
    }
    assert_eq!(dockers.note(Docker::Second, &database), "older");
    assert!(dir.is_dir());
    assert!(state.registry_mutex().lock().unwrap().contains("notes"));
    assert!(lucidos_gateway_storage::trash::list(state.app_data())
        .unwrap()
        .is_empty());

    dockers.switch(Docker::First);
    assert_eq!(remove(&state).await, None);
    assert_eq!(dockers.databases(Docker::First), "");
    assert!(!dir.exists());

    let trash = lucidos_gateway_storage::trash::list(state.app_data()).unwrap();
    dockers.sql(
        Docker::Second,
        "postgres",
        &format!("DROP DATABASE \"{database}\""),
    );
    dockers.switch(Docker::Second);
    state.restore_trash(&trash[0].id).await.unwrap();
    assert_eq!(dockers.note(Docker::Second, &database), "mine");
    assert_eq!(
        marker::read(&dir).unwrap(),
        Some(format!("{}/{database}", dockers.cluster(Docker::Second)))
    );
    assert_eq!(open(&state, "notes").await, None, "it opens where it is");
}

#[tokio::test]
async fn a_new_removal_stops_when_its_own_docker_lost_the_database() {
    let dockers = two_dockers!("a_new_removal_stops_when_its_own_docker_lost_the_database");
    let state = dockers.state();
    let (ws, dir, database) = recorded_workspace(&dockers, &state);
    dockers.sql(
        Docker::First,
        "postgres",
        &format!("DROP DATABASE \"{database}\""),
    );
    let refusal = remove(&state).await.expect("a missing database refuses");
    assert!(
        refusal.starts_with(&format!("notes: {MISSING}")),
        "{refusal}"
    );
    assert!(remove_confirmed(&state, &ws).await.starts_with(MISSING));
    assert!(dir.is_dir());
}

#[tokio::test]
async fn an_interrupted_removal_finishes_only_in_its_own_docker() {
    use lucidos_gateway_storage::trash::{Entry, Phase};
    let dockers = two_dockers!("an_interrupted_removal_finishes_only_in_its_own_docker");
    let state = dockers.state();
    let database = postgres::database_name("notes").unwrap();
    dockers.migrated_database(Docker::Second, &database, "older");
    let deleted = state.app_data().join("deleted");
    // Before its copy, after the move but before the drop, and just after it.
    for (moved, dropped) in [(false, false), (true, false), (true, true)] {
        dockers.switch(Docker::First);
        let (ws, dir, _) = recorded_workspace(&dockers, &state);
        let (mut entry, root) = Entry::prepare(&deleted, &ws, dir.clone(), |path| {
            if moved {
                postgres::cleanup_dump(
                    &state.storage().pg_backend,
                    state.app_data(),
                    "notes",
                    &dir,
                    path,
                )?;
            }
            Ok(())
        })
        .unwrap();
        if moved {
            entry.move_folder(&root).unwrap();
        }
        let id = root.file_name().unwrap().to_str().unwrap().to_owned();
        let journal = std::fs::read(root.join("entry.json")).unwrap();

        dockers.switch(Docker::Second);
        if moved {
            std::fs::create_dir_all(&dir).unwrap();
        }
        let refusal = state.finish_trash_delete(&id, "device").await.unwrap_err();
        assert_eq!(refusal.message(), REMOVE_ELSEWHERE);
        // A switch after the first check, for example while the copy ran.
        let refusal = state
            .advance_deletion(
                &ws,
                &mut entry,
                &root,
                &finish_delete::PostgresDeletion(&state),
            )
            .await
            .unwrap_err();
        assert!(refusal.to_string().contains(REMOVE_ELSEWHERE), "{refusal}");
        let refusal = state
            .reconcile_cleanup_entry(
                &mut entry,
                &root,
                &cleanup_actions::FrozenResource::registered(ws),
                &mut |_| async { Ok(false) },
            )
            .await
            .unwrap_err();
        assert_eq!(refusal.to_string(), REMOVE_ELSEWHERE);
        assert_eq!(std::fs::read(root.join("entry.json")).unwrap(), journal);
        assert!(!root.join(".database.dump.redo").exists());
        assert_eq!(dockers.note(Docker::Second, &database), "older");
        assert!(state.registry_mutex().lock().unwrap().contains("notes"));

        dockers.switch(Docker::First);
        if dropped {
            dockers.sql(
                Docker::First,
                "postgres",
                &format!("DROP DATABASE \"{database}\""),
            );
        }
        state.finish_trash_delete(&id, "device").await.unwrap();
        assert_eq!(
            Entry::load(&deleted, &id).unwrap().0.phase,
            Phase::Completed
        );
        assert_eq!(dockers.databases(Docker::First), "");
        assert!(!state.registry_mutex().lock().unwrap().contains("notes"));
    }
}

/// The Docker can change after a removal's first check, so each step refuses.
#[tokio::test]
async fn no_step_of_a_removal_acts_on_another_docker() {
    use finish_delete::{DeletionDatabase, PostgresDeletion};
    use lucidos_gateway_storage::trash::Entry;
    let dockers = two_dockers!("no_step_of_a_removal_acts_on_another_docker");
    let state = dockers.state();
    let (ws, dir, database) = recorded_workspace(&dockers, &state);
    let deleted = state.app_data().join("deleted");
    let steps = PostgresDeletion(&state);
    let operation = "0123456789abcdef0123456789abcdef";
    let copy = dockers.root.path().join("copy.dump");
    let backend = &state.storage().pg_backend;

    dockers.switch(Docker::Second);
    for older in [false, true] {
        if older {
            dockers.migrated_database(Docker::Second, &database, "older");
        }
        let _ = std::fs::remove_file(&copy);
        for refusal in [
            steps.exists(&ws, &dir).await.map(drop),
            steps.dump(&ws, &dir, copy.clone()).await,
            steps.mark_original(&ws, &dir, operation.into()).await,
            steps.drop_database(&ws, &dir).await,
        ] {
            let refusal = refusal.unwrap_err().to_string();
            assert!(refusal.contains(REMOVE_ELSEWHERE), "{refusal}");
        }
        assert_eq!(std::fs::metadata(&copy).unwrap().len(), 0);
    }
    assert_eq!(dockers.note(Docker::Second, &database), "older");
    let comments = "SELECT count(*) FROM pg_shdescription WHERE description LIKE 'lucidos-trash:%'";
    assert_eq!(dockers.sql(Docker::Second, "postgres", comments), "0");

    let refused = Entry::prepare(&deleted, &ws, dir.clone(), |path| {
        postgres::cleanup_dump(backend, state.app_data(), "notes", &dir, path)
    });
    assert!(refused.is_err());
    let id = lucidos_gateway_storage::trash::list(state.app_data()).unwrap()[0]
        .id
        .clone();
    assert!(!Entry::load(&deleted, &id).unwrap().0.dump_ready);

    dockers.switch(Docker::First);
    state.finish_trash_delete(&id, "device").await.unwrap();
    assert_eq!(dockers.databases(Docker::First), "");
    state.restore_trash(&id).await.unwrap();
    assert_eq!(dockers.note(Docker::First, &database), "mine");
}

#[tokio::test]
async fn a_backup_moves_a_workspace_to_the_other_docker() {
    let dockers = two_dockers!("a_backup_moves_a_workspace_to_the_other_docker");
    let state = dockers.state();
    recorded_workspace(&dockers, &state);
    let archive = dockers.root.path().join("archive.age");
    let restore = |id: &str| {
        let port = state.registry_mutex().lock().unwrap().allocate_port();
        let ws = Workspace::gateway_provisioned(id.into(), id.into(), port.unwrap());
        state.run_restore(ws, &archive, "unused")
    };

    dockers.switch(Docker::Second);
    restore("moved").await.unwrap();
    assert_eq!(open(&state, "moved").await, None, "a new name opens");

    dockers.switch(Docker::First);
    assert_eq!(remove(&state).await, None);
    dockers.switch(Docker::Second);
    restore("notes").await.unwrap();
    assert_eq!(open(&state, "notes").await, None, "the old name opens");
    for id in ["moved", "notes"] {
        let database = postgres::database_name(id).unwrap();
        assert_eq!(dockers.note(Docker::Second, &database), "restored");
    }
}

#[tokio::test]
async fn a_trash_restore_keeps_the_proof_that_its_database_was_wiped() {
    use lucidos_gateway_storage::trash::Entry;
    let dockers = two_dockers!("a_trash_restore_keeps_the_proof_that_its_database_was_wiped");
    let state = dockers.state();
    let (ws, dir, database) = recorded_workspace(&dockers, &state);
    let recorded = marker::read(&dir).unwrap();
    let deleted = state.app_data().join("deleted");
    let backend = state.storage().pg_backend.clone();
    let (mut entry, root) = Entry::prepare(&deleted, &ws, dir.clone(), |path| {
        postgres::cleanup_dump(&backend, state.app_data(), "notes", &dir, path)
    })
    .unwrap();
    let operation = entry.deletion_operation.clone().unwrap();
    postgres::cleanup_mark_original(&backend, state.app_data(), "notes", &dir, &operation).unwrap();
    entry.move_folder(&root).unwrap();
    dockers.sql(Docker::First, &database, "DROP TABLE _sqlx_migrations");

    let id = root.file_name().unwrap().to_str().unwrap();
    state.restore_trash(id).await.unwrap();
    assert_eq!(marker::read(&dir).unwrap(), recorded);
}

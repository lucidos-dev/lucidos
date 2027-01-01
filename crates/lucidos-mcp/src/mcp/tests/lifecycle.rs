use super::exchange::TEST_BOUND;
use super::*;
use crate::core::credentials::CredentialStore;
use crate::core::preferences::PreferenceStore;
use crate::core::{AuthType, McpEnvValue};
use crate::engine::event_bus::EventBus;

fn slow_to_start(tools: &[&str]) -> StubServer {
    StubServer::new(&priced_tools(tools)).sets("STUB_START_DELAY", "1".to_string())
}

/// `setup` stores a new launch line, which the guard would refuse unasked.
async fn guard_off(pool: &sqlx::PgPool) {
    PreferenceStore::set_row_for_test(pool, crate::core::prefs::COMMAND_GUARD.key(), "false")
        .await
        .unwrap();
}

async fn setup(manager: &McpManager, thread: uuid::Uuid, stub: &StubServer) -> String {
    manager
        .setup_server(
            thread,
            "stub",
            "Stub",
            &stub.command,
            &[],
            &stub.registered_env(),
        )
        .await
        .unwrap_or_else(|e| e.to_string())
}

async fn enable(manager: &McpManager, thread: uuid::Uuid) -> String {
    manager
        .enable_for_thread(thread, "stub", McpEnablementSource::User, EventMeta::NONE)
        .await
        .map_or_else(|e| e.to_string(), |outcome| outcome.describe("stub"))
}

async fn within<T>(what: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(TEST_BOUND, what)
        .await
        .expect("a lock was never released")
}

#[tokio::test]
async fn a_switch_flipped_while_the_server_starts_holds_once_it_runs() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = slow_to_start(&["alpha", "beta"]);
    let (manager, _bus) = manager_with(&pool, "stub", &stub).await;
    let thread = thread_enabling(&manager, &["stub"]).await;

    let (started, ()) = within(async {
        tokio::join!(manager.start_server("stub"), async {
            stub.await_spawned().await;
            manager
                .set_tool_disabled("stub", "beta", true, None)
                .await
                .unwrap()
                .expect("the server exists");
            manager.set_auto_approve("stub", true, None).await.unwrap();
        })
    })
    .await;
    started.unwrap();

    assert_eq!(
        offered_names(&manager.tool_surface(thread, usize::MAX).await),
        ["mcp__stub__alpha"]
    );
    let refused = manager
        .call_tool(thread, "stub", "beta", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("switched off"), "{refused}");
    let (_, _, auto_approve) = manager
        .call_tool(thread, "stub", "alpha", serde_json::json!({}))
        .await
        .unwrap();
    assert!(auto_approve);

    crate::test_support::teardown_test_db(&db_name).await;
}

#[derive(Clone, Copy, Debug)]
enum Way {
    Start,
    Enable,
    Setup,
}

/// Brings the slow stub up one way, runs `meanwhile` once its process exists,
/// and returns what the start said.
async fn while_starting(
    manager: &McpManager,
    stub: &StubServer,
    thread: uuid::Uuid,
    way: Way,
    meanwhile: impl std::future::Future<Output = ()>,
) -> String {
    let _ = std::fs::remove_file(&stub.pid_file);
    let start = async {
        match way {
            Way::Start => match manager.start_server("stub").await {
                Ok(_) => "started".to_string(),
                Err(e) => e.to_string(),
            },
            Way::Enable => enable(manager, thread).await,
            Way::Setup => setup(manager, thread, stub).await,
        }
    };
    let (said, ()) = within(async {
        tokio::join!(start, async {
            stub.await_spawned().await;
            meanwhile.await;
        })
    })
    .await;
    said
}

#[tokio::test]
async fn a_server_removed_while_it_starts_leaves_nothing_behind() {
    for way in [Way::Start, Way::Enable, Way::Setup] {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        guard_off(&pool).await;
        let stub = slow_to_start(&["alpha"]);
        let (manager, bus) = manager_with(&pool, "stub", &stub).await;
        let thread = crate::test_support::seed_chat_thread(&bus, "go").await;

        let said = while_starting(&manager, &stub, thread, way, async {
            assert!(manager.remove_server("stub", None).await.unwrap());
        })
        .await;

        assert!(
            !stub.is_alive(),
            "{way:?}: the process outlived the removal"
        );
        assert!(manager.running.read().await.is_empty(), "{way:?}");
        assert!(manager.enabled_servers(thread).await.is_empty(), "{way:?}");
        let finished_first = match way {
            Way::Start => said == "started",
            Way::Enable | Way::Setup => said.contains("enabled in this thread"),
        };
        assert!(
            finished_first || said.contains("was removed"),
            "{way:?}: {said}"
        );

        crate::test_support::teardown_test_db(&db_name).await;
    }
}

#[tokio::test]
async fn a_server_stopped_while_it_starts_is_enabled_in_no_thread() {
    for way in [Way::Enable, Way::Setup] {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        guard_off(&pool).await;
        let stub = slow_to_start(&["alpha"]);
        let (manager, bus) = manager_with(&pool, "stub", &stub).await;
        let thread = crate::test_support::seed_chat_thread(&bus, "go").await;

        let said = while_starting(&manager, &stub, thread, way, async {
            manager.stop_everywhere("stub", None).await.unwrap();
        })
        .await;

        assert!(!stub.is_alive(), "{way:?}");
        assert!(manager.enabled_servers(thread).await.is_empty(), "{way:?}");
        assert!(said.contains("was stopped"), "{way:?}: {said}");
        assert!(
            enable(&manager, thread)
                .await
                .contains("enabled in this thread"),
            "{way:?}: a later enable is a new decision"
        );

        crate::test_support::teardown_test_db(&db_name).await;
    }
}

#[tokio::test]
async fn a_start_from_a_row_read_before_the_removal_fails() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    guard_off(&pool).await;
    let stub = StubServer::new(&priced_tools(&["alpha"]));
    let (manager, bus) = manager_with(&pool, "stub", &stub).await;
    let thread = crate::test_support::seed_chat_thread(&bus, "go").await;
    let stale = McpServerStore::get(&pool, "stub").await.unwrap().unwrap();
    manager.remove_server("stub", None).await.unwrap();

    let error = manager.start_loaded(&stale).await.unwrap_err().to_string();
    assert!(error.contains("was removed"), "{error}");
    assert!(!stub.pid_file.exists(), "nothing may spawn");
    assert!(manager
        .mark_enabled(
            thread,
            "stub",
            McpEnablementSource::User,
            EventMeta::NONE,
            EnableIf::Registered,
        )
        .await
        .is_err());
    assert!(manager.enabled_servers(thread).await.is_empty());

    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_sub_thread_takes_over_only_what_its_parent_still_uses_and_never_waits() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = StubServer::new(&priced_tools(&["alpha"]));
    let (manager, bus) = manager_with(&pool, "stub", &stub).await;
    let parent = thread_enabling(&manager, &["stub"]).await;
    let child = crate::test_support::seed_chat_thread(&bus, "child").await;
    let late = crate::test_support::seed_chat_thread(&bus, "late").await;

    let start_lock = manager.start_lock("stub");
    let starting = start_lock.lock().await;
    within(manager.inherit_enabled(parent, child)).await;
    drop(starting);
    assert!(manager.enabled_servers(child).await.contains("stub"));

    manager.stop_everywhere("stub", None).await.unwrap();
    assert!(manager
        .mark_enabled(
            late,
            "stub",
            McpEnablementSource::Parent,
            EventMeta::NONE,
            EnableIf::StillOnIn(parent),
        )
        .await
        .is_err());
    assert!(manager.enabled_servers(late).await.is_empty());

    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_changed_setup_that_fails_leaves_the_server_off() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    guard_off(&pool).await;
    let old = StubServer::new(&priced_tools(&["alpha"]));
    let new = StubServer::new(&priced_tools(&["beta"]));
    let mut broken = StubServer::new(&[]);
    broken.command = "/nonexistent/mcp-server".to_string();
    let (manager, bus) = manager_with(&pool, "stub", &old).await;
    let thread = crate::test_support::seed_chat_thread(&bus, "go").await;
    manager.start_server("stub").await.unwrap();

    let said = setup(&manager, thread, &broken).await;
    assert!(said.contains("the server is now off"), "{said}");
    assert!(!old.is_alive(), "the old settings must not keep running");
    assert!(!manager.list_servers().await.unwrap()[0].running);
    assert!(manager.start_server("stub").await.is_err());

    let said = setup(&manager, thread, &new).await;
    assert!(said.contains("1 tools available"), "{said}");
    assert!(new.is_alive());
    assert_eq!(
        manager.start_server("stub").await.unwrap(),
        McpStartOutcome::AlreadyRunning { tool_count: 1 }
    );
    manager.stop_server("stub").await.unwrap();

    crate::test_support::teardown_test_db(&db_name).await;
}

async fn store_credential(pool: &sqlx::PgPool, bus: &EventBus, name: &str) {
    CredentialStore::upsert(
        pool,
        bus,
        name,
        &[],
        AuthType::Secret,
        "sk-stub-secret",
        None,
        None,
        None,
    )
    .await
    .expect("credential");
}

#[tokio::test]
async fn a_setup_that_reports_an_error_stops_the_old_process_only_if_the_row_changed() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    guard_off(&pool).await;
    let stub = StubServer::new(&priced_tools(&["alpha"]));
    let (manager, bus) = manager_with(&pool, "stub", &stub).await;
    let thread = crate::test_support::seed_chat_thread(&bus, "go").await;
    let owned = "mcp-stub-STUB_KEY";
    store_credential(&pool, &bus, owned).await;
    let with_key = |credential: &str| {
        let mut env = stub.registered_env();
        env.insert(
            "STUB_KEY".to_string(),
            McpEnvValue::Credential {
                credential: credential.to_string(),
            },
        );
        env
    };
    let setup_with = |env| {
        let (manager, command) = (&manager, &stub.command);
        async move {
            manager
                .setup_server(thread, "stub", "Stub", command, &[], &env)
                .await
        }
    };
    setup_with(with_key(owned)).await.unwrap();
    assert!(stub.is_alive());

    setup_with(with_key("missing")).await.unwrap_err();
    assert!(stub.is_alive(), "nothing was saved, so nothing changes");

    sqlx::raw_sql(
        "CREATE FUNCTION refuse_delete() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'cannot delete'; END $$; \
         CREATE TRIGGER refuse_delete BEFORE DELETE ON credentials \
         FOR EACH ROW EXECUTE FUNCTION refuse_delete()",
    )
    .execute(&pool)
    .await
    .unwrap();
    let error = setup_with(stub.registered_env()).await.unwrap_err();
    assert!(error.to_string().contains("Saved MCP server"), "{error}");
    assert!(!stub.is_alive(), "the saved row no longer matches it");
    assert!(manager.running.read().await.is_empty());

    crate::test_support::teardown_test_db(&db_name).await;
}

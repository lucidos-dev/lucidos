use super::*;
use crate::core::credentials::CredentialStore;
use crate::core::environment_variables::EnvironmentVariableStore;
use crate::core::{AuthType, McpEnvValue};
use crate::engine::event_bus::EventBus;
use crate::engine::thread_events::{agent_tool_actor, device_actor};
use uuid::Uuid;

const AGENT_SAVED: &str = "NPM_CONFIG_REGISTRY";
const OWNER_SAVED: &str = "AWS_PROFILE";
const HELD: &str = "GIT_SSH_COMMAND";

async fn save(bus: &EventBus, name: &str, actor: MessageOrigin) {
    EnvironmentVariableStore::upsert(bus, name, "the-value", Some(actor))
        .await
        .expect("save");
}

fn agent() -> MessageOrigin {
    agent_tool_actor(Uuid::new_v4())
}

fn owner() -> MessageOrigin {
    device_actor("owner-phone")
}

async fn save_one_of_each(bus: &EventBus) {
    save(bus, AGENT_SAVED, agent()).await;
    save(bus, HELD, agent()).await;
    save(bus, OWNER_SAVED, owner()).await;
}

async fn give_a_credential(pool: &sqlx::PgPool, bus: &EventBus, stub: &StubServer) {
    CredentialStore::upsert(
        pool,
        bus,
        "stub-key",
        &[],
        AuthType::Secret,
        "sk-stub-secret",
        None,
        None,
        None,
    )
    .await
    .expect("credential");
    let mut env = stub.registered_env();
    env.insert(
        "STUB_KEY".to_string(),
        McpEnvValue::Credential {
            credential: "stub-key".to_string(),
        },
    );
    McpServerStore::register(pool, bus, "stub", "Stub", &stub.command, &[], &env, None)
        .await
        .expect("register");
}

/// Starts the server and returns the names it was given one of the saved values under.
async fn names_received(manager: &McpManager, stub: &StubServer) -> Vec<String> {
    manager.start_server("stub").await.expect("start");
    let env = std::fs::read_to_string(stub.env_file()).expect("the stub wrote its environment");
    manager.stop_server("stub").await.expect("stop");
    let mut names: Vec<String> = env
        .lines()
        .filter_map(|line| line.strip_suffix("=the-value"))
        .map(str::to_string)
        .collect();
    names.sort();
    names
}

async fn notices(pool: &sqlx::PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT payload->'data'->>'message' FROM events \
         WHERE event_type = 'NotificationCreated' ORDER BY sequence",
    )
    .fetch_all(pool)
    .await
    .expect("notices")
}

#[tokio::test]
async fn a_server_without_a_credential_gets_what_agent_commands_get() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = StubServer::new(&priced_tools(&["alpha"])).writes_its_env();
    let (manager, bus) = manager_with(&pool, "stub", &stub).await;
    save_one_of_each(&bus).await;

    assert_eq!(
        names_received(&manager, &stub).await,
        [OWNER_SAVED, AGENT_SAVED]
    );
    assert!(notices(&pool).await.is_empty());

    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_server_with_a_credential_gets_only_what_the_owner_saved_and_says_so_once() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = StubServer::new(&priced_tools(&["alpha"])).writes_its_env();
    let (manager, bus) = manager_with_unapproved(&pool, "stub", &stub).await;
    give_a_credential(&pool, &bus, &stub).await;
    approve_all(&manager).await;
    save_one_of_each(&bus).await;

    assert_eq!(names_received(&manager, &stub).await, [OWNER_SAVED]);
    let sent = notices(&pool).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].contains("`Stub`") && sent[0].contains(&format!("`{AGENT_SAVED}`")),
        "{sent:?}"
    );
    for absent in [OWNER_SAVED, HELD, "the-value", "sk-stub-secret"] {
        assert!(!sent[0].contains(absent), "{absent}: {sent:?}");
    }

    names_received(&manager, &stub).await;
    save(&bus, AGENT_SAVED, agent()).await;
    names_received(&manager, &stub).await;
    assert_eq!(notices(&pool).await.len(), 1, "a restart repeats nothing");

    save(&bus, "KUBECONFIG", agent()).await;
    names_received(&manager, &stub).await;
    assert_eq!(notices(&pool).await.len(), 2, "another name is news");

    save(&bus, AGENT_SAVED, owner()).await;
    save(&bus, "KUBECONFIG", owner()).await;
    assert_eq!(
        names_received(&manager, &stub).await,
        [OWNER_SAVED, "KUBECONFIG", AGENT_SAVED]
    );
    assert_eq!(notices(&pool).await.len(), 2, "the owner settled it");

    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_server_that_cannot_start_still_names_the_variable_it_lacked() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = StubServer::new(&[]).fails_tools_list("no registry");
    let (manager, bus) = manager_with_unapproved(&pool, "stub", &stub).await;
    give_a_credential(&pool, &bus, &stub).await;
    approve_all(&manager).await;
    save(&bus, AGENT_SAVED, agent()).await;

    assert!(manager.start_server("stub").await.is_err());
    assert_eq!(notices(&pool).await.len(), 1);

    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_servers_own_value_wins_and_needs_no_notice() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let mut stub = StubServer::new(&priced_tools(&["alpha"])).writes_its_env();
    stub.env
        .insert(AGENT_SAVED.to_string(), "its-own".to_string());
    let (manager, bus) = manager_with(&pool, "stub", &stub).await;
    save(&bus, AGENT_SAVED, agent()).await;
    assert!(names_received(&manager, &stub).await.is_empty());

    give_a_credential(&pool, &bus, &stub).await;
    approve_all(&manager).await;
    assert!(names_received(&manager, &stub).await.is_empty());
    assert!(notices(&pool).await.is_empty());

    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_key_the_server_holds_as_a_plain_value_counts_as_a_credential() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = StubServer::new(&priced_tools(&["alpha"])).writes_its_env();
    let (manager, bus) = manager_with(&pool, "stub", &stub).await;
    save_one_of_each(&bus).await;
    let by_name = ("SEARCH_API_KEY", "sk-stub-secret");
    let in_a_url = (
        "DATABASE_URI",
        "postgresql://app:sk-stub-secret@db.example.com/x",
    );
    let in_a_header = ("MCP_HEADERS", "Authorization: Bearer sk-stub-secret");
    let flag = ["--api-key".to_string(), "sk-stub-secret".to_string()];
    for (args, var) in [
        (&flag[..], None),
        (&[], Some(by_name)),
        (&[], Some(in_a_url)),
        (&[], Some(in_a_header)),
    ] {
        let mut env = stub.registered_env();
        env.extend(var.map(|(name, value)| (name.into(), McpEnvValue::Plain(value.into()))));
        McpServerStore::register(&pool, &bus, "stub", "Stub", &stub.command, args, &env, None)
            .await
            .expect("register");
        approve_all(&manager).await;
        assert_eq!(
            names_received(&manager, &stub).await,
            [OWNER_SAVED],
            "{args:?} {var:?}"
        );
    }
    assert_eq!(notices(&pool).await.len(), 1);

    crate::test_support::teardown_test_db(&db_name).await;
}

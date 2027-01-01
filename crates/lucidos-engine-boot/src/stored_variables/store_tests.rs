//! The environment variable store's database tests. They sit beside the startup
//! steps that read it, to keep `lucidos-store` under its size limit.

use sqlx::PgPool;
use uuid::Uuid;

use crate::test_support::{in_engine_child, setup_test_db, teardown_test_db, MockEventEmitter};
use lucidos_store::core::environment_variables::{
    apply_to_process_env, EnvironmentVariableStore, Reach, SavedVariable, VariableAuthor,
    AGENT_ENGINE_NAMES, AGENT_LUCIDOS_NAMES,
};
use lucidos_store::engine::event_bus::{BusEvent, EventBusEmitter};
use lucidos_store::engine::thread_events::{
    agent_thread_actor, agent_tool_actor, device_actor, ActorMode, EventMeta, MessageOrigin,
    ThreadEvent,
};

/// Names an agent may not set today, each stored before that rule existed.
const USERS_NAMES: &[&str] = &["GIT_SSH_COMMAND", "BASH_ENV", "LUCIDOS_LOCAL_BASE_URL"];
/// Names an agent may set, each able to steer a process outside the sandbox.
const STEERING_NAMES: &[&str] = &[
    "PYTHONHOME",
    "PROMPT_COMMAND",
    "ZDOTDIR",
    "HTTPS_PROXY",
    "SSL_CERT_FILE",
    "NPM_CONFIG_REGISTRY",
    "RUSTC",
    "CLAUDE_CONFIG_DIR",
];
const RESERVED: &str = "LUCIDOS_STATIC_DIR";

fn agent() -> Option<MessageOrigin> {
    Some(agent_tool_actor(Uuid::new_v4()))
}

fn owner() -> Option<MessageOrigin> {
    Some(device_actor("owner-phone"))
}

fn unattested() -> Option<MessageOrigin> {
    Some(MessageOrigin::UnattestedCaller {
        mode: ActorMode::Engine,
        user_agent: None,
        claimed_device_id: None,
        claimed_local_token: true,
        claimed_workspace: None,
        claimed_thread_id: None,
    })
}

async fn save(bus: &MockEventEmitter, name: &str, actor: Option<MessageOrigin>) {
    EnvironmentVariableStore::upsert(bus, name, "v", actor)
        .await
        .expect("save");
}

async fn call_tool(bus: &MockEventEmitter, tool: &str, args: serde_json::Value) {
    bus.emit(BusEvent::Thread {
        thread_id: Uuid::new_v4(),
        event: ThreadEvent::ToolCalled {
            name: tool.to_string(),
            args,
            description: String::new(),
        },
        meta: EventMeta::NONE,
    })
    .await
    .expect("tool call");
}

async fn saved(pool: &PgPool, name: &str) -> SavedVariable {
    EnvironmentVariableStore::saved(pool)
        .await
        .expect("saved")
        .into_iter()
        .find(|saved| saved.variable.name == name)
        .expect("the row")
}

fn names(pairs: Vec<(String, String)>) -> Vec<String> {
    pairs.into_iter().map(|(name, _)| name).collect()
}

#[test]
fn an_owner_saved_value_loads_everywhere() {
    for name in USERS_NAMES.iter().chain(STEERING_NAMES) {
        assert_eq!(
            Reach::of(name, VariableAuthor::Owner),
            Reach::Everywhere,
            "{name}"
        );
    }
}

#[test]
fn an_agent_saved_value_is_held_under_a_name_that_is_the_users() {
    for name in USERS_NAMES {
        assert_eq!(
            Reach::of(name, VariableAuthor::Agent),
            Reach::Held,
            "{name}"
        );
        assert_eq!(
            Reach::of(name, VariableAuthor::Unknown),
            Reach::Everywhere,
            "an unknown author keeps {name}"
        );
    }
}

#[test]
fn a_value_not_saved_by_the_owner_stays_in_agent_commands() {
    for author in [VariableAuthor::Agent, VariableAuthor::Unknown] {
        for name in STEERING_NAMES {
            assert_eq!(
                Reach::of(name, author),
                Reach::AgentCommands,
                "{author:?} {name}"
            );
        }
        for name in AGENT_LUCIDOS_NAMES.iter().chain(AGENT_ENGINE_NAMES) {
            assert_eq!(
                Reach::of(name, author),
                Reach::Everywhere,
                "{author:?} {name}"
            );
        }
    }
}

#[test]
fn a_reserved_name_loads_nowhere_for_anyone() {
    for author in [
        VariableAuthor::Owner,
        VariableAuthor::Agent,
        VariableAuthor::Unknown,
    ] {
        assert_eq!(Reach::of(RESERVED, author), Reach::Reserved, "{author:?}");
    }
}

#[tokio::test]
async fn the_newest_set_event_names_the_author() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let subprocess = Some(agent_thread_actor(Uuid::new_v4()));
    for (name, actor, author) in [
        ("BY_OWNER", owner(), VariableAuthor::Owner),
        ("BY_TOOL", agent(), VariableAuthor::Agent),
        ("BY_SUBPROCESS", subprocess, VariableAuthor::Agent),
        ("BY_UNATTESTED", unattested(), VariableAuthor::Unknown),
        ("BY_NOBODY", None, VariableAuthor::Unknown),
    ] {
        save(&bus, name, actor).await;
        assert_eq!(saved(&pool, name).await.author, author, "{name}");
    }

    save(&bus, "BY_OWNER", agent()).await;
    assert_eq!(saved(&pool, "BY_OWNER").await.author, VariableAuthor::Agent);
    EnvironmentVariableStore::update(&bus, "BY_OWNER", "v", owner())
        .await
        .expect("the owner saves the same value");
    assert_eq!(saved(&pool, "BY_OWNER").await.author, VariableAuthor::Owner);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_old_event_with_no_author_is_an_agents_when_a_tool_call_set_the_name() {
    use serde_json::json;
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let current = "env_vars";
    let retired = "set_environment_variable";
    for (name, tool, args, author) in [
        (
            "NEW_TOOL",
            current,
            json!({"action": "set", "name": " NEW_TOOL ", "value": "v"}),
            VariableAuthor::Agent,
        ),
        (
            "OLD_TOOL",
            retired,
            json!({"name": "OLD_TOOL", "value": "v"}),
            VariableAuthor::Agent,
        ),
        (
            "OLD_TOOL_SET",
            retired,
            json!({"action": "set", "name": "OLD_TOOL_SET", "value": "v"}),
            VariableAuthor::Agent,
        ),
        (
            "ONLY_DELETED",
            current,
            json!({"action": "delete", "name": "ONLY_DELETED"}),
            VariableAuthor::Unknown,
        ),
        (
            "NO_ACTION",
            current,
            json!({"name": "NO_ACTION", "value": "v"}),
            VariableAuthor::Unknown,
        ),
        (
            "OTHER_TOOL",
            "run_bash",
            json!({"action": "set", "name": "OTHER_TOOL"}),
            VariableAuthor::Unknown,
        ),
    ] {
        call_tool(&bus, tool, args).await;
        save(&bus, name, None).await;
        assert_eq!(saved(&pool, name).await.author, author, "{name}");
    }

    let args = json!({"action": "set", "name": "LONG_AGO", "value": "v"});
    call_tool(&bus, current, args.clone()).await;
    sqlx::query(
        "UPDATE events SET created = created - interval '2 minutes' WHERE event_type = 'ToolCalled'",
    )
    .execute(&pool)
    .await
    .expect("age the call");
    save(&bus, "LONG_AGO", None).await;
    call_tool(&bus, current, args).await;
    assert_eq!(
        saved(&pool, "LONG_AGO").await.author,
        VariableAuthor::Unknown,
        "a call a minute before, or after, proves nothing"
    );

    call_tool(
        &bus,
        current,
        json!({"action": "set", "name": "BY_OWNER", "value": "v"}),
    )
    .await;
    save(&bus, "BY_OWNER", owner()).await;
    assert_eq!(
        saved(&pool, "BY_OWNER").await.author,
        VariableAuthor::Owner,
        "a recorded author outranks a nearby call"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_held_value_loads_nowhere_until_the_owner_saves_it() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let held = "GIT_SSH_COMMAND";
    save(&bus, held, agent()).await;
    save(&bus, RESERVED, agent()).await;

    assert_eq!(saved(&pool, held).await.reach, Reach::Held);
    for pairs in [
        EnvironmentVariableStore::agent_pairs(&pool).await.unwrap(),
        EnvironmentVariableStore::engine_pairs(&pool).await.unwrap(),
    ] {
        assert!(pairs.is_empty(), "{pairs:?}");
    }
    assert_eq!(
        names(
            EnvironmentVariableStore::pairs_to_mask(&pool)
                .await
                .unwrap()
        ),
        [held],
        "a held value is still masked"
    );

    save(&bus, held, owner()).await;
    for pairs in [
        EnvironmentVariableStore::agent_pairs(&pool).await.unwrap(),
        EnvironmentVariableStore::engine_pairs(&pool).await.unwrap(),
    ] {
        assert_eq!(names(pairs), [held]);
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_write_whose_author_cannot_be_recorded_changes_nothing() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    save(&bus, "MY_FLAG", owner()).await;
    sqlx::query(
        "ALTER TABLE events ADD CONSTRAINT refuse_every_append CHECK (sequence < 0) NOT VALID",
    )
    .execute(&pool)
    .await
    .expect("break the event log");

    let upserted = EnvironmentVariableStore::upsert(&bus, "MY_FLAG", "planted", agent()).await;
    let updated = EnvironmentVariableStore::update(&bus, "MY_FLAG", "planted", agent()).await;
    let created = EnvironmentVariableStore::upsert(&bus, "NEW", "planted", agent()).await;
    let deleted = EnvironmentVariableStore::delete(&bus, "MY_FLAG", agent()).await;

    let rows: Vec<(String, String)> = EnvironmentVariableStore::list(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|v| (v.name, v.value))
        .collect();
    assert_eq!(rows, [("MY_FLAG".to_string(), "v".to_string())]);
    assert!(upserted.is_err() && updated.is_err() && created.is_err() && deleted.is_err());
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_engine_loads_only_its_own_share_and_a_failed_read_widens_neither() {
    if !in_engine_child(
        "stored_variables::store_tests::the_engine_loads_only_its_own_share_and_a_failed_read_widens_neither",
    )
    .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    save(&bus, "MY_FLAG", owner()).await;
    save(&bus, "PYTHONHOME", agent()).await;
    save(&bus, "GIT_SSH_COMMAND", agent()).await;
    let closed = PgPool::connect_with((*pool.connect_options()).clone())
        .await
        .expect("a second pool");
    closed.close().await;

    apply_to_process_env(&pool).await;

    assert_eq!(std::env::var("MY_FLAG").as_deref(), Ok("v"));
    for absent in ["PYTHONHOME", "GIT_SSH_COMMAND"] {
        assert_ne!(std::env::var(absent).as_deref(), Ok("v"), "{absent}");
    }
    for source in [&pool, &closed] {
        assert_eq!(
            names(EnvironmentVariableStore::spawn_pairs(source, "Test").await),
            ["MY_FLAG", "PYTHONHOME"]
        );
        assert_eq!(
            names(EnvironmentVariableStore::engine_spawn_pairs(source, "Test").await),
            ["MY_FLAG"]
        );
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn every_mutation_announces_and_a_no_op_delete_does_not() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    async fn emitted(pool: &PgPool, event_type: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = $1")
            .bind(event_type)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    EnvironmentVariableStore::upsert(&bus, "MY_FLAG", "1", None)
        .await
        .unwrap();
    assert_eq!(emitted(&pool, "EnvironmentVariableSet").await, 1);

    EnvironmentVariableStore::update(&bus, "MY_FLAG", "2", None)
        .await
        .unwrap();
    assert_eq!(emitted(&pool, "EnvironmentVariableSet").await, 2);

    assert!(
        !EnvironmentVariableStore::update(&bus, "MISSING", "x", None)
            .await
            .unwrap()
    );
    assert_eq!(
        emitted(&pool, "EnvironmentVariableSet").await,
        2,
        "an update that matched no row must not announce"
    );

    assert!(EnvironmentVariableStore::delete(&bus, "MY_FLAG", None)
        .await
        .unwrap());
    assert_eq!(emitted(&pool, "EnvironmentVariableDeleted").await, 1);
    assert!(!EnvironmentVariableStore::delete(&bus, "MY_FLAG", None)
        .await
        .unwrap());
    assert_eq!(
        emitted(&pool, "EnvironmentVariableDeleted").await,
        1,
        "second delete removes nothing and therefore announces nothing"
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn agent_pairs_round_trip_and_filter_reserved() {
    let (pool, db) = setup_test_db().await;

    let bus = MockEventEmitter::with_pool(pool.clone());
    EnvironmentVariableStore::upsert(&bus, "MY_FLAG", "1", None)
        .await
        .expect("upsert MY_FLAG");
    EnvironmentVariableStore::upsert(&bus, "LUCIDOS_REPO", "my-repo", None)
        .await
        .expect("upsert LUCIDOS_REPO");
    EnvironmentVariableStore::upsert(&bus, "LUCIDOS_DATABASE_URL", "evil", None)
        .await
        .expect("upsert reserved row");

    let pairs = EnvironmentVariableStore::agent_pairs(&pool)
        .await
        .expect("agent_pairs");

    assert!(
        pairs.contains(&("MY_FLAG".to_string(), "1".to_string())),
        "user var must be injected"
    );
    assert!(
        pairs.contains(&("LUCIDOS_REPO".to_string(), "my-repo".to_string())),
        "non-reserved LUCIDOS_* var must be injected"
    );
    assert!(
        !pairs.iter().any(|(k, _)| k == "LUCIDOS_DATABASE_URL"),
        "reserved engine-owned name must never reach injection"
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn upsert_replaces_value_and_update_requires_existing() {
    let (pool, db) = setup_test_db().await;

    let bus = MockEventEmitter::with_pool(pool.clone());
    EnvironmentVariableStore::upsert(&bus, "FOO", "one", None)
        .await
        .expect("insert");
    EnvironmentVariableStore::upsert(&bus, "FOO", "two", None)
        .await
        .expect("upsert replace");
    let got = EnvironmentVariableStore::get(&pool, "FOO")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(got.value, "two");

    assert!(
        EnvironmentVariableStore::update(&bus, "FOO", "three", None)
            .await
            .expect("update existing"),
        "update of existing row returns true"
    );
    assert!(
        !EnvironmentVariableStore::update(&bus, "MISSING", "x", None)
            .await
            .expect("update missing"),
        "update of missing row returns false"
    );
    assert!(EnvironmentVariableStore::delete(&bus, "FOO", None)
        .await
        .expect("delete"),);
    assert!(EnvironmentVariableStore::get(&pool, "FOO")
        .await
        .expect("get after delete")
        .is_none());

    teardown_test_db(&db).await;
}

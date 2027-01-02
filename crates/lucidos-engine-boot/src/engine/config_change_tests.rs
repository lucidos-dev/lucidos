use std::collections::HashMap;
use std::sync::RwLock;

use super::*;
use crate::core::McpServerStore;
use crate::engine::event_bus::EventBus;
use crate::engine::trigger_writes::TriggerRegistryWriter;
use crate::gateway_users::User;
use crate::test_support::{setup_test_db, teardown_test_db};
use crate::triggers::TriggerConfig;

fn device(id: &str) -> MessageOrigin {
    MessageOrigin::Device {
        device_id: id.into(),
    }
}

fn person(id: &str, devices: &[&str]) -> User {
    User {
        id: id.into(),
        name: id.to_uppercase(),
        emails: vec![],
        device_ids: devices.iter().map(|d| d.to_string()).collect(),
    }
}

fn team() -> UserSnapshot {
    UserSnapshot {
        users: vec![
            person("sam", &["sam-phone", "sam-laptop"]),
            person("kim", &["kim-phone"]),
        ],
        relayed: vec![],
    }
}

struct TestMcpStoreHandle {
    pool: sqlx::PgPool,
    bus: EventBus,
}

#[async_trait::async_trait]
impl crate::mcp::McpManagerHandle for TestMcpStoreHandle {
    fn tool_surface_generation(&self) -> u64 {
        0
    }

    async fn setup_server(
        &self,
        _thread_id: Uuid,
        _id: &str,
        _name: &str,
        _command: &str,
        _args: &[String],
        _env: &HashMap<String, crate::core::McpEnvValue>,
    ) -> Result<String, BoxError> {
        Err("unused in test".into())
    }

    async fn enable_for_thread(
        &self,
        _thread_id: Uuid,
        _id: &str,
        _by: crate::engine::thread_events::McpEnablementSource,
        _meta: crate::engine::thread_events::EventMeta,
    ) -> Result<crate::mcp::McpStartOutcome, BoxError> {
        Err("unused in test".into())
    }

    async fn disable_for_thread(
        &self,
        _thread_id: Uuid,
        _id: &str,
        _by: crate::engine::thread_events::McpEnablementSource,
        _meta: crate::engine::thread_events::EventMeta,
    ) -> Result<bool, BoxError> {
        Ok(false)
    }

    async fn enable_listed(
        &self,
        _thread_id: Uuid,
        _server_ids: &[String],
    ) -> Vec<crate::mcp::McpStartFailure> {
        Vec::new()
    }

    async fn start_enabled_servers(&self, _thread_id: Uuid) -> Vec<crate::mcp::McpStartFailure> {
        Vec::new()
    }

    async fn stop_everywhere(
        &self,
        _id: &str,
        _actor: Option<MessageOrigin>,
    ) -> Result<Option<crate::mcp::McpStopOutcome>, BoxError> {
        Ok(None)
    }

    async fn start_server(&self, _id: &str) -> Result<crate::mcp::McpStartOutcome, BoxError> {
        Err("unused in test".into())
    }

    async fn start_loaded(
        &self,
        _server: &crate::core::McpServer,
    ) -> Result<crate::mcp::McpStartOutcome, BoxError> {
        Err("unused in test".into())
    }

    fn launch_fingerprint(&self, _server: &crate::core::McpServer) -> Result<String, BoxError> {
        Err("unused in test".into())
    }

    async fn approve_launch(
        &self,
        _server: &crate::core::McpServer,
        _actor: Option<MessageOrigin>,
    ) -> Result<(), BoxError> {
        Err("unused in test".into())
    }

    async fn is_launch_approved(
        &self,
        _server: &crate::core::McpServer,
    ) -> Result<bool, sqlx::Error> {
        Ok(false)
    }

    async fn stop_server(&self, _id: &str) -> Result<crate::mcp::McpStopOutcome, BoxError> {
        Ok(crate::mcp::McpStopOutcome::WasNotRunning)
    }

    async fn remove_server(
        &self,
        id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, BoxError> {
        Ok(crate::core::McpServerStore::unregister(&self.pool, &self.bus, id, actor).await?)
    }

    async fn set_tool_disabled(
        &self,
        id: &str,
        tool_name: &str,
        disabled: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<Option<crate::core::McpToolSwitches>, BoxError> {
        Ok(crate::core::McpServerStore::set_tool_disabled(
            &self.pool, &self.bus, id, tool_name, disabled, actor,
        )
        .await?)
    }

    async fn list_servers(&self) -> Result<Vec<crate::mcp::McpServerStatus>, BoxError> {
        Ok(Vec::new())
    }

    async fn set_auto_approve(
        &self,
        id: &str,
        auto_approve: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<String, BoxError> {
        crate::core::McpServerStore::set_auto_approve(
            &self.pool,
            &self.bus,
            id,
            auto_approve,
            actor,
        )
        .await?;
        Ok(id.to_string())
    }

    async fn not_enabled_refusal(
        &self,
        _thread_id: Uuid,
        _server_id: &str,
        _wire_name: &str,
    ) -> Option<String> {
        None
    }

    async fn call_tool(
        &self,
        _thread_id: Uuid,
        _server_id: &str,
        _tool_name: &str,
        _arguments: serde_json::Value,
    ) -> Result<(crate::mcp::McpToolOutput, String, bool), BoxError> {
        Err("unused in test".into())
    }

    async fn tool_surface(
        &self,
        _thread_id: Uuid,
        _char_ceiling: usize,
    ) -> crate::mcp::McpToolSurface {
        crate::mcp::McpToolSurface {
            tools: Vec::new(),
            generation: 0,
            dropped: Vec::new(),
            servers: Default::default(),
        }
    }

    async fn budget(
        &self,
        model: &str,
        context_window: usize,
    ) -> Result<crate::mcp::McpBudget, BoxError> {
        Ok(crate::mcp::McpBudget::new(
            model,
            context_window,
            &[],
            Vec::new(),
        ))
    }

    async fn server_lines(
        &self,
        _enabled: &std::collections::BTreeSet<String>,
        _failures: &[crate::mcp::McpStartFailure],
        _trigger_listing: Option<&[String]>,
    ) -> Vec<String> {
        Vec::new()
    }

    async fn enabled_servers(&self, _thread_id: Uuid) -> std::collections::BTreeSet<String> {
        Default::default()
    }

    async fn inherit_enabled(&self, _parent: Uuid, _child: Uuid) {}
}

struct Bench {
    pool: sqlx::PgPool,
    db: String,
    bus: EventBus,
    configs: RwLock<HashMap<String, TriggerConfig>>,
    write_lock: tokio::sync::Mutex<()>,
    workspace: tempfile::TempDir,
    mcp: std::sync::Arc<dyn crate::mcp::McpManagerHandle>,
}

impl Bench {
    async fn new() -> Self {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let workspace = tempfile::tempdir().unwrap();
        let mcp: std::sync::Arc<dyn crate::mcp::McpManagerHandle> =
            std::sync::Arc::new(TestMcpStoreHandle {
                pool: pool.clone(),
                bus: bus.clone(),
            });
        Self {
            pool,
            db,
            bus,
            configs: RwLock::new(HashMap::new()),
            write_lock: tokio::sync::Mutex::new(()),
            workspace,
            mcp,
        }
    }

    fn targets(&self) -> UndoTargets<'_> {
        UndoTargets {
            pool: &self.pool,
            bus: &self.bus,
            triggers: TriggerRegistryWriter {
                event_bus: &self.bus,
                trigger_configs: &self.configs,
                workspace_path: self.workspace.path(),
                write_lock: &self.write_lock,
            },
            mcp: self.mcp.clone(),
        }
    }

    async fn last_change(&self, event_type: &str) -> (Uuid, ConfigChange) {
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM events WHERE event_type = $1 ORDER BY sequence DESC LIMIT 1",
        )
        .bind(event_type)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        let change = stored_change(&self.pool, id)
            .await
            .unwrap()
            .expect("a config change");
        (id, change)
    }

    async fn undo_last(&self, event_type: &str) -> ConfigChange {
        let (id, change) = self.last_change(event_type).await;
        let notice = notice(&change, id, &team()).expect("a team notice");
        assert!(notice.message.starts_with("SAM "), "{}", notice.message);
        assert_eq!(notice.tap, Tap::UndoConfigChange { event_id: id });
        assert_eq!(notice.audience, Some(vec!["kim-phone".to_string()]));
        let undo = change.undo.clone().expect("undoable");
        let need = undo.need_in(self.targets().triggers.trigger_configs);
        assert!(apply_undo(
            &self.targets(),
            id,
            undo.clone(),
            device("kim-phone"),
            &need
        )
        .await
        .unwrap());
        let need = undo.need_in(self.targets().triggers.trigger_configs);
        assert!(
            !apply_undo(&self.targets(), id, undo, device("kim-phone"), &need)
                .await
                .unwrap(),
            "a second undo finds the config moved on"
        );
        change
    }

    fn trigger_name(&self, id: &str) -> Option<String> {
        self.configs.read().unwrap().get(id).map(|c| c.name.clone())
    }

    async fn done(self) {
        teardown_test_db(&self.db).await;
    }
}

#[test]
fn a_tool_change_inverts_only_when_one_tool_moved() {
    let a = || "a".to_string();
    let b = || "b".to_string();
    assert_eq!(one_toggled(&[], &[a()]), Some((a(), true)));
    assert_eq!(one_toggled(&[a(), b()], &[b()]), Some((a(), false)));
    assert_eq!(one_toggled(&[a()], &[b()]), None);
    assert_eq!(one_toggled(&[a()], &[a()]), None);

    assert_eq!(
        tool_switch_toggled(&[], &[], &[a()], &[]),
        Some((a(), true)),
        "leaving the re-enabled list is a switch-off"
    );
    assert_eq!(
        tool_switch_toggled(&[], &[], &[], &[a()]),
        Some((a(), false))
    );
    assert_eq!(tool_switch_toggled(&[], &[a()], &[], &[b()]), None);
}

#[test]
fn an_event_keyed_on_wire_names_offers_no_undo() {
    let old_row = serde_json::json!({
        "type": "McpServerDisabledToolsChanged",
        "data": {
            "server_id": "srv",
            "disabled_tools": [],
            "previous": ["mcp__srv__alpha"],
        },
    });
    let change = change_of("McpServerDisabledToolsChanged", &old_row).expect("still a change");
    assert_eq!(change.undo, None);
}

#[test]
fn an_undo_that_restores_a_coding_agent_grant_is_named() {
    let config = |granted: bool| {
        TriggerConfig::from_created_payload(&serde_json::json!({
            "trigger_id": "t1", "name": "T", "schedule": ["0 0 8 * * *"],
            "run": { "type": "intent", "intent": "x" },
            "coding_agent_grant": granted,
        }))
        .unwrap()
    };
    let undo = |write, granted: bool| ConfigUndo::WriteTrigger {
        write,
        trigger_id: "t1".to_string(),
        payload: config(granted).to_created_payload(),
    };
    let revoked = config(false);
    let granted = config(true);

    assert!(grants(&undo(TriggerWrite::Updated, true), Some(&revoked)));
    assert!(grants(&undo(TriggerWrite::Created, true), None));
    assert!(!grants(&undo(TriggerWrite::Updated, true), Some(&granted)));
    assert!(!grants(&undo(TriggerWrite::Updated, false), Some(&granted)));
    assert!(!grants(&undo(TriggerWrite::Deleted, true), Some(&revoked)));
    let mut rewritten = granted.clone();
    rewritten.apply_update(&serde_json::json!({ "mcp_servers": ["slack"] }));
    assert!(grants(&undo(TriggerWrite::Updated, true), Some(&rewritten)));
    assert_eq!(
        ConfigUndo::RemoveMcpServer {
            server_id: "s".to_string()
        }
        .need(None),
        ConfigUndoNeed::Caller
    );
}

#[test]
fn undo_requires_the_owner_to_restore_a_program_grant() {
    assert_undo_restoring_needs_the_owner(serde_json::json!({
        "program_grants": [{ "pattern": "Python" }],
    }));
}

#[test]
fn undo_requires_the_owner_to_restore_or_revoke_a_folder_grant() {
    let (granted, revoked) = assert_undo_restoring_needs_the_owner(serde_json::json!({
        "folder_grants": [{ "folder": "/outside/reports", "device": 1, "inode": 10 }],
    }));
    let revoke = ConfigUndo::WriteTrigger {
        write: TriggerWrite::Updated,
        trigger_id: "t1".into(),
        payload: revoked.to_created_payload(),
    };
    assert!(grants(&revoke, Some(&granted)));
}

fn grants(undo: &ConfigUndo, current: Option<&TriggerConfig>) -> bool {
    matches!(undo.need(current), ConfigUndoNeed::Trigger(need) if need.owner_grant)
}

#[test]
fn a_trigger_undo_names_only_the_limits_it_moves() {
    let config = |extra: serde_json::Value| {
        let mut payload = serde_json::json!({
            "trigger_id": "t1", "name": "T", "schedule": ["0 0 8 * * *"],
            "run": { "type": "intent", "intent": "x" },
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        TriggerConfig::from_created_payload(&payload).unwrap()
    };
    let need = |write, to: &TriggerConfig, current: Option<&TriggerConfig>| {
        let undo = ConfigUndo::WriteTrigger {
            write,
            trigger_id: "t1".into(),
            payload: to.to_created_payload(),
        };
        match undo.need(current) {
            ConfigUndoNeed::Trigger(need) => need,
            other => panic!("{other:?}"),
        }
    };
    let plain = config(serde_json::json!({}));
    let limited = config(serde_json::json!({
        "context_ceiling": "off", "model": "m", "reasoning_effort": "high",
    }));

    let raised = need(TriggerWrite::Updated, &limited, Some(&plain));
    assert_eq!(raised.ceiling, limited.context_ceiling);
    assert_eq!(raised.chat_pick, Some(chat_pick(&limited)));
    assert_eq!(need(TriggerWrite::Created, &limited, None), raised);
    assert_eq!(
        need(TriggerWrite::Deleted, &limited, Some(&plain)),
        TriggerUndoNeed::default()
    );

    let mut renamed = limited.clone();
    renamed.name = "Renamed".into();
    assert_eq!(
        need(TriggerWrite::Updated, &limited, Some(&renamed)),
        TriggerUndoNeed::default(),
        "a full snapshot asks only about what it changes"
    );
}

#[test]
fn a_credential_undo_names_what_its_direct_change_needs() {
    let restore = |auth_type, env_var_name: Option<&str>| {
        ConfigUndo::RestoreCredential {
            service_name: "s".into(),
            metadata: CredentialMetadata {
                auth_type,
                base_urls: vec![],
                auth_header: "Authorization".into(),
                env_var_name: env_var_name.map(str::to_string),
            },
        }
        .need(None)
    };
    let account = AuthType::OnepasswordServiceAccount;
    assert_eq!(restore(account, None), ConfigUndoNeed::ServiceAccount);
    assert_eq!(restore(AuthType::Bearer, None), ConfigUndoNeed::Caller);
    assert_eq!(
        restore(AuthType::Bearer, Some("CHROME")),
        ConfigUndoNeed::CredentialEnvName("CHROME".into())
    );
    let delete = |auth_type| {
        ConfigUndo::DeleteCredential {
            service_name: "s".into(),
            auth_type,
        }
        .need(None)
    };
    assert_eq!(delete(account), ConfigUndoNeed::ServiceAccount);
    assert_eq!(delete(AuthType::Bearer), ConfigUndoNeed::Caller);
}

#[tokio::test]
async fn an_undo_whose_need_moved_since_the_check_writes_nothing() {
    let bench = Bench::new().await;
    let writer = bench.targets().triggers;
    let sam = || Some(device("sam-phone"));
    for (write, payload) in [
        (
            TriggerWrite::Created,
            serde_json::json!({
                "trigger_id": "t-1", "name": "Inbox", "schedule": ["0 0 8 * * *"],
                "timezone": "UTC", "run": { "type": "intent", "intent": "x" },
                "context_ceiling": "off",
            }),
        ),
        (
            TriggerWrite::Updated,
            serde_json::json!({ "trigger_id": "t-1", "context_ceiling": null }),
        ),
    ] {
        writer.write(write, "t-1", payload, sam()).await.unwrap();
    }
    let id: Uuid = sqlx::query_scalar("SELECT id FROM events WHERE event_type = 'TriggerUpdated'")
        .fetch_one(&bench.pool)
        .await
        .unwrap();
    let undo = stored_change(&bench.pool, id)
        .await
        .unwrap()
        .unwrap()
        .undo
        .unwrap();
    let stale = ConfigUndoNeed::Trigger(TriggerUndoNeed::default());
    assert!(
        !apply_undo(&bench.targets(), id, undo, device("kim-phone"), &stale)
            .await
            .unwrap()
    );
    assert_eq!(bench.configs.read().unwrap()["t-1"].context_ceiling, None);
    bench.done().await;
}

fn assert_undo_restoring_needs_the_owner(
    grant: serde_json::Value,
) -> (TriggerConfig, TriggerConfig) {
    let mut config = TriggerConfig::from_created_payload(&serde_json::json!({
        "trigger_id": "t1", "name": "T", "schedule": ["0 0 8 * * *"],
        "run": { "type": "intent", "intent": "x" },
    }))
    .unwrap();
    let revoked = config.clone();
    config.apply_update(&grant);
    let update = ConfigUndo::WriteTrigger {
        write: TriggerWrite::Updated,
        trigger_id: "t1".into(),
        payload: config.to_created_payload(),
    };
    let create = ConfigUndo::WriteTrigger {
        write: TriggerWrite::Created,
        trigger_id: "t1".into(),
        payload: config.to_created_payload(),
    };

    assert!(grants(&update, Some(&revoked)));
    assert!(grants(&create, None));
    assert!(!grants(&update, Some(&config)));
    (config, revoked)
}

#[tokio::test]
async fn a_repository_add_and_remove_each_undo() {
    let bench = Bench::new().await;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().to_string_lossy().to_string();
    let repo = RepositoryStore::register(
        &bench.pool,
        &bench.bus,
        "Example",
        &path,
        Some("notes"),
        None,
        Some(device("sam-phone")),
    )
    .await
    .unwrap();

    bench.undo_last("RepositoryAdded").await;
    assert!(RepositoryStore::get(&bench.pool, repo.id)
        .await
        .unwrap()
        .is_none());

    RepositoryStore::register(
        &bench.pool,
        &bench.bus,
        "Example",
        &path,
        Some("notes"),
        None,
        None,
    )
    .await
    .unwrap();
    RepositoryStore::unregister(&bench.pool, &bench.bus, repo.id, Some(device("sam-phone")))
        .await
        .unwrap();
    bench.undo_last("RepositoryRemoved").await;
    let back = RepositoryStore::get(&bench.pool, repo.id)
        .await
        .unwrap()
        .expect("restored");
    assert_eq!(
        (back.name.as_str(), back.description.as_deref()),
        ("Example", Some("notes"))
    );
    bench.done().await;
}

#[tokio::test]
async fn undo_never_restores_a_repository_that_reaches_into_a_private_folder() {
    let bench = Bench::new().await;
    let repos = crate::core::git::test_support::PrivateRepos::new(bench.workspace.path()).await;
    for (shape, repo) in &repos.reaching {
        let path = repo.display().to_string();
        let sam = || Some(device("sam-phone"));
        let repo =
            RepositoryStore::register(&bench.pool, &bench.bus, shape, &path, None, None, None)
                .await
                .unwrap();
        RepositoryStore::unregister(&bench.pool, &bench.bus, repo.id, sam())
            .await
            .unwrap();
        let (id, change) = bench.last_change("RepositoryRemoved").await;
        let undo = change.undo.expect("undoable");
        let need = undo.need_in(bench.targets().triggers.trigger_configs);
        let told = apply_undo(&bench.targets(), id, undo, device("kim-phone"), &need).await;
        let refused = told.expect_err(shape).to_string();
        assert!(
            refused.contains("in a private folder"),
            "{shape}: {refused}"
        );
        assert!(RepositoryStore::list(&bench.pool).await.unwrap().is_empty());
    }
    bench.done().await;
}

#[tokio::test]
async fn a_trigger_create_update_delete_and_pause_each_undo() {
    let bench = Bench::new().await;
    let writer = bench.targets().triggers;
    let sam = || Some(device("sam-phone"));
    writer
        .write(
            TriggerWrite::Created,
            "t-1",
            serde_json::json!({
                "trigger_id": "t-1", "name": "Inbox", "slug": "inbox", "schedule": [],
                "timezone": "UTC", "run": { "type": "intent", "intent": "triage" },
                "on": [{ "event_type": "MailReceived" }],
            }),
            sam(),
        )
        .await
        .unwrap();

    writer
        .write(
            TriggerWrite::Updated,
            "t-1",
            serde_json::json!({ "trigger_id": "t-1", "name": "Renamed" }),
            sam(),
        )
        .await
        .unwrap();
    bench.undo_last("TriggerUpdated").await;
    assert_eq!(bench.trigger_name("t-1").as_deref(), Some("Inbox"));

    writer
        .write(
            TriggerWrite::Disabled,
            "t-1",
            serde_json::json!({ "trigger_id": "t-1", "paused": true }),
            sam(),
        )
        .await
        .unwrap();
    bench.undo_last("TriggerDisabled").await;
    assert!(!bench.configs.read().unwrap()["t-1"].paused);

    writer
        .write(
            TriggerWrite::Deleted,
            "t-1",
            serde_json::json!({ "trigger_id": "t-1", "name": "Inbox" }),
            sam(),
        )
        .await
        .unwrap();
    bench.undo_last("TriggerDeleted").await;
    assert_eq!(bench.trigger_name("t-1").as_deref(), Some("Inbox"));

    writer
        .write(
            TriggerWrite::Created,
            "t-2",
            serde_json::json!({
                "trigger_id": "t-2", "name": "Second", "schedule": [], "timezone": "UTC",
                "run": { "type": "intent", "intent": "x" }, "on": [{ "event_type": "X" }],
            }),
            sam(),
        )
        .await
        .unwrap();
    bench.undo_last("TriggerCreated").await;
    assert_eq!(bench.trigger_name("t-2"), None);
    bench.done().await;
}

#[tokio::test]
async fn an_mcp_server_add_auto_approve_and_tool_change_each_undo() {
    let bench = Bench::new().await;
    let sam = || Some(device("sam-phone"));
    McpServerStore::register(
        &bench.pool,
        &bench.bus,
        "srv",
        "Srv",
        "cmd",
        &[],
        &HashMap::new(),
        sam(),
    )
    .await
    .unwrap();
    bench.undo_last("McpServerRegistered").await;
    assert!(McpServerStore::get(&bench.pool, "srv")
        .await
        .unwrap()
        .is_none());

    McpServerStore::register(
        &bench.pool,
        &bench.bus,
        "srv",
        "Srv",
        "cmd",
        &[],
        &HashMap::new(),
        None,
    )
    .await
    .unwrap();

    bench
        .mcp
        .set_auto_approve("srv", true, sam())
        .await
        .unwrap();
    bench.undo_last("McpServerUpdated").await;
    let server = McpServerStore::get(&bench.pool, "srv")
        .await
        .unwrap()
        .unwrap();
    assert!(!server.auto_approve);

    let switches = || async {
        McpServerStore::get(&bench.pool, "srv")
            .await
            .unwrap()
            .unwrap()
            .switches
    };
    let toggle = |tool: &'static str, disabled: bool| {
        let mcp = bench.mcp.clone();
        async move {
            mcp.set_tool_disabled("srv", tool, disabled, sam())
                .await
                .unwrap()
                .expect("the server exists")
        }
    };

    toggle("alpha", true).await;
    bench.undo_last("McpServerDisabledToolsChanged").await;
    assert!(!switches().await.tool_disabled("srv", "alpha"));

    toggle("alpha", true).await;
    toggle("alpha", false).await;
    bench.undo_last("McpServerDisabledToolsChanged").await;
    assert!(
        switches().await.tool_disabled("srv", "alpha"),
        "undoing an ordinary switch-on switches it off again"
    );

    sqlx::query(
        "UPDATE mcp_servers SET legacy_disabled_wire_names = ARRAY['mcp__srv__a_b'] \
         WHERE id = 'srv'",
    )
    .execute(&bench.pool)
    .await
    .unwrap();
    toggle("a.b", false).await;
    bench.undo_last("McpServerDisabledToolsChanged").await;
    assert!(
        switches().await.tool_disabled("srv", "a.b"),
        "undoing a switch-on over a legacy entry refuses the tool again"
    );

    toggle("a.b", false).await;
    toggle("a.b", true).await;
    bench.undo_last("McpServerDisabledToolsChanged").await;
    assert!(
        !switches().await.tool_disabled("srv", "a.b"),
        "undoing a switch-off of a re-enabled tool offers it again"
    );
    assert!(switches().await.tool_disabled("srv", "a_b"));

    McpServerStore::register(
        &bench.pool,
        &bench.bus,
        "srv",
        "Srv",
        "cmd2",
        &[],
        &HashMap::new(),
        sam(),
    )
    .await
    .unwrap();
    let (_, change) = bench.last_change("McpServerRegistered").await;
    assert_eq!(change.undo, None, "a re-registration's old env is sealed");
    bench.done().await;
}

#[tokio::test]
async fn a_deleted_credential_comes_back_without_its_value() {
    let bench = Bench::new().await;
    let secret = "s3cret-value-never-in-events";
    CredentialStore::upsert(
        &bench.pool,
        &bench.bus,
        "github",
        &["https://api.github.com".to_string()],
        AuthType::Bearer,
        secret,
        Some("Authorization"),
        Some("GITHUB_TOKEN"),
        Some(device("sam-phone")),
    )
    .await
    .unwrap();
    let id = CredentialStore::id_of(&bench.pool, "github", AuthType::Bearer)
        .await
        .unwrap()
        .unwrap();
    CredentialStore::delete(&bench.pool, &bench.bus, id, Some(device("sam-phone")))
        .await
        .unwrap();

    let change = bench.undo_last("CredentialDeleted").await;
    assert!(!change.what.contains(secret));
    let back = CredentialStore::get(&bench.pool, "github")
        .await
        .unwrap()
        .expect("restored");
    assert_eq!(back.stored_value(), "", "the value is never restored");
    assert_eq!(back.base_urls, vec!["https://api.github.com".to_string()]);
    assert_eq!(back.env_var_name.as_deref(), Some("GITHUB_TOKEN"));

    let leaks: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE payload::text LIKE '%' || $1 || '%'")
            .bind(secret)
            .fetch_one(&bench.pool)
            .await
            .unwrap();
    assert_eq!(leaks, 0, "a secret value never reaches an event");
    bench.done().await;
}

#[tokio::test]
async fn an_added_credential_undoes_by_deleting_it() {
    let bench = Bench::new().await;
    CredentialStore::upsert(
        &bench.pool,
        &bench.bus,
        "openai",
        &[],
        AuthType::Bearer,
        "value",
        None,
        None,
        Some(device("sam-phone")),
    )
    .await
    .unwrap();
    bench.undo_last("CredentialCreated").await;
    assert!(CredentialStore::get(&bench.pool, "openai")
        .await
        .unwrap()
        .is_none());

    CredentialStore::upsert(
        &bench.pool,
        &bench.bus,
        "openai",
        &[],
        AuthType::Bearer,
        "rotated",
        None,
        None,
        Some(device("sam-phone")),
    )
    .await
    .unwrap();
    CredentialStore::upsert(
        &bench.pool,
        &bench.bus,
        "openai",
        &[],
        AuthType::Bearer,
        "rotated-again",
        None,
        None,
        Some(device("sam-phone")),
    )
    .await
    .unwrap();
    let (_, change) = bench.last_change("CredentialUpdated").await;
    assert_eq!(change.undo, None, "a value change cannot be undone");
    bench.done().await;
}

async fn undo_as_kim(bench: &Bench, event_id: Uuid) -> bool {
    let change = stored_change(&bench.pool, event_id).await.unwrap().unwrap();
    let undo = change.undo.expect("undoable");
    let need = undo.need_in(bench.targets().triggers.trigger_configs);
    apply_undo(&bench.targets(), event_id, undo, device("kim-phone"), &need)
        .await
        .unwrap()
}

#[tokio::test]
async fn undo_refuses_once_a_later_change_touched_the_same_thing() {
    let bench = Bench::new().await;
    let writer = bench.targets().triggers;
    let sam = || Some(device("sam-phone"));
    writer
        .write(
            TriggerWrite::Created,
            "t-1",
            serde_json::json!({
                "trigger_id": "t-1", "name": "Inbox", "slug": "inbox", "schedule": [],
                "timezone": "UTC", "run": { "type": "intent", "intent": "triage" },
                "on": [{ "event_type": "MailReceived" }],
            }),
            sam(),
        )
        .await
        .unwrap();
    for name in ["Sam's name", "Kim's name"] {
        writer
            .write(
                TriggerWrite::Updated,
                "t-1",
                serde_json::json!({ "trigger_id": "t-1", "name": name }),
                sam(),
            )
            .await
            .unwrap();
    }
    let sams: Uuid = sqlx::query_scalar(
        "SELECT id FROM events WHERE event_type = 'TriggerUpdated' ORDER BY sequence LIMIT 1",
    )
    .fetch_one(&bench.pool)
    .await
    .unwrap();
    assert!(!undo_as_kim(&bench, sams).await, "Kim's later edit stands");
    assert_eq!(bench.trigger_name("t-1").as_deref(), Some("Kim's name"));
    bench.done().await;
}

#[tokio::test]
async fn a_restored_trigger_mints_a_fresh_slug_when_its_own_is_taken() {
    let bench = Bench::new().await;
    let writer = bench.targets().triggers;
    let sam = || Some(device("sam-phone"));
    let created = |id: &str| {
        serde_json::json!({
            "trigger_id": id, "name": "Daily digest", "slug": "daily-digest", "schedule": [],
            "timezone": "UTC", "run": { "type": "intent", "intent": "digest" },
            "on": [{ "event_type": "X" }],
        })
    };
    writer
        .write(TriggerWrite::Created, "t-1", created("t-1"), sam())
        .await
        .unwrap();
    writer
        .write(
            TriggerWrite::Deleted,
            "t-1",
            serde_json::json!({ "trigger_id": "t-1", "name": "Daily digest" }),
            sam(),
        )
        .await
        .unwrap();
    let (deleted, _) = bench.last_change("TriggerDeleted").await;
    writer
        .write(TriggerWrite::Created, "t-2", created("t-2"), sam())
        .await
        .unwrap();

    assert!(undo_as_kim(&bench, deleted).await);
    let slug = |id: &str| bench.configs.read().unwrap()[id].slug.clone();
    assert_eq!(slug("t-2"), "daily-digest");
    assert_ne!(
        slug("t-1"),
        "daily-digest",
        "two triggers never share a slug"
    );
    bench.done().await;
}

#[tokio::test]
async fn a_restored_credential_never_overwrites_a_live_one() {
    let bench = Bench::new().await;
    let save = |auth_type, value: &'static str| {
        CredentialStore::upsert(
            &bench.pool,
            &bench.bus,
            "github",
            &[],
            auth_type,
            value,
            None,
            None,
            Some(device("sam-phone")),
        )
    };
    save(AuthType::Bearer, "old").await.unwrap();
    let id = CredentialStore::id_of(&bench.pool, "github", AuthType::Bearer)
        .await
        .unwrap()
        .unwrap();
    CredentialStore::delete(&bench.pool, &bench.bus, id, Some(device("sam-phone")))
        .await
        .unwrap();
    let (deleted, change) = bench.last_change("CredentialDeleted").await;
    save(AuthType::ApiKey, "kims-real-token").await.unwrap();

    assert!(!undo_as_kim(&bench, deleted).await);
    let Some(ConfigUndo::RestoreCredential {
        service_name,
        metadata,
    }) = change.undo
    else {
        panic!("a restore");
    };
    assert!(
        !CredentialStore::restore(&bench.pool, &bench.bus, &service_name, &metadata, None)
            .await
            .unwrap(),
        "the store refuses too, whatever the type"
    );
    let live = CredentialStore::get(&bench.pool, "github")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(live.stored_value(), "kims-real-token");
    bench.done().await;
}

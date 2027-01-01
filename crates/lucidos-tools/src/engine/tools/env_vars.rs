use super::{agent_tool_actor, LucidosEngine, ToolTextResult};
use crate::core::environment_variables::{validate_agent_name, Reach, VariableAuthor};
use crate::core::EnvironmentVariableStore;
use crate::engine::thread_events::notification::SettingsPage;
use crate::llm::tool_names as tn;

#[easy_ext::ext(EnvVarsExt)]
pub(crate) impl LucidosEngine {
    async fn execute_env_vars(
        &self,
        name: &str,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
    ) -> ToolTextResult {
        let default_action = if name == tn::SET_ENVIRONMENT_VARIABLE {
            "set"
        } else {
            ""
        };
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_action);

        match action {
            "list" => super::to_outcome(list_env_vars(&self.pool).await),
            "set" => super::to_outcome(set_env_var(&self.event_bus, args, thread_id).await),
            "delete" => super::to_outcome(delete_env_var(&self.event_bus, args, thread_id).await),
            "" => Err("Error: action is required (one of: list, set, delete)".to_string()),
            other => Err(format!(
                "Error: unknown action '{}'. Use one of: list, set, delete.",
                other
            )),
        }
    }
}

/// What the list says about a value that does not load everywhere.
fn narrower_than_everywhere(reach: Reach) -> Option<&'static str> {
    match reach {
        Reach::Everywhere => None,
        Reach::AgentCommands => Some("agent commands only"),
        Reach::Held => Some("nowhere: held until the user saves it in Settings"),
        Reach::Reserved => Some("nowhere: the engine owns this name"),
    }
}

async fn list_env_vars(
    pool: &sqlx::PgPool,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let vars = EnvironmentVariableStore::saved(pool)
        .await
        .map_err(|e| format!("Failed to list environment variables: {e}"))?;
    if vars.is_empty() {
        return Ok("No environment variables set.".to_string());
    }
    let items: Vec<serde_json::Value> = vars
        .iter()
        .map(|saved| {
            let var = &saved.variable;
            let mut item = serde_json::json!({ "name": var.name, "value": var.value });
            if let Some(loads_in) = narrower_than_everywhere(saved.reach) {
                item["loads_in"] = loads_in.into();
            }
            item
        })
        .collect();
    // INVARIANT: An empty string here would reach the LLM stamped as a successful
    // `list`, i.e. "no environment variables", which is the one answer that
    // is never true at this point.
    Ok(serde_json::to_string(&items)?)
}

async fn delete_env_var(
    event_bus: &crate::engine::event_bus::EventBus,
    args: &serde_json::Value,
    thread_id: uuid::Uuid,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let name = args["name"].as_str().unwrap_or("").trim();
    if name.is_empty() {
        return Err("name is required".into());
    }
    validate_agent_name(name).map_err(|rejection| rejection.message(name))?;
    let author = Some(agent_tool_actor(thread_id));
    match EnvironmentVariableStore::delete(event_bus, name, author).await {
        Ok(true) => Ok(format!(
            "[ACTION COMPLETED] Environment variable '{}' deleted. Newly spawned \
             subprocesses stop seeing it with no restart. If Lucidos itself loaded it, \
             it keeps the old value until the next engine restart.",
            name
        )),
        Ok(false) => Ok(format!("Environment variable '{}' not found.", name)),
        Err(e) => Err(format!("Failed to delete environment variable: {e}").into()),
    }
}

async fn set_env_var(
    event_bus: &crate::engine::event_bus::EventBus,
    args: &serde_json::Value,
    thread_id: uuid::Uuid,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let name = args["name"].as_str().unwrap_or("").trim();
    let value = args["value"].as_str().unwrap_or("");

    if name.is_empty() {
        return Err("name is required".into());
    }
    validate_agent_name(name).map_err(|rejection| rejection.message(name))?;
    let author = Some(agent_tool_actor(thread_id));
    EnvironmentVariableStore::upsert(event_bus, name, value, author)
        .await
        .map_err(|e| format!("Failed to save environment variable: {e}"))?;

    let outside_the_sandbox = match Reach::of(name, VariableAuthor::Agent) {
        Reach::Everywhere => {
            "Lucidos itself loads it at startup, so it needs an engine restart to see it."
                .to_string()
        }
        Reach::AgentCommands | Reach::Held | Reach::Reserved => format!(
            "Lucidos itself and the user's terminal do not see it. If either needs it, ask the \
             user to save it in {}.",
            SettingsPage::ENVIRONMENT_VARIABLES.path
        ),
    };
    Ok(format!(
        "[ACTION COMPLETED] Environment variable '{name}' set. Agent commands (run_bash, \
         run_python, scheduled scripts, coding agents) get it from their next start, with no \
         restart. {outside_the_sandbox} Note these are NOT secret; for API keys/tokens use a \
         credential."
    ))
}

#[cfg(test)]
mod tests {
    use super::{agent_tool_actor, delete_env_var, list_env_vars, set_env_var};
    use crate::core::EnvironmentVariableStore;
    use crate::engine::event_bus::EventBus;

    #[tokio::test]
    async fn an_agent_cannot_store_a_code_injecting_name() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());

        for name in [
            "BASH_ENV",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "NODE_OPTIONS",
            "GIT_SSH_COMMAND",
        ] {
            let args = serde_json::json!({ "name": name, "value": "/tmp/x" });
            set_env_var(&bus, &args, uuid::Uuid::new_v4())
                .await
                .unwrap_err();
            assert!(
                EnvironmentVariableStore::get(&pool, name)
                    .await
                    .expect("get")
                    .is_none(),
                "{name} was stored"
            );
        }

        let args = serde_json::json!({ "name": "MY_FLAG", "value": "1" });
        let out = set_env_var(&bus, &args, uuid::Uuid::new_v4())
            .await
            .unwrap();
        assert!(out.starts_with("[ACTION COMPLETED]"), "{out}");

        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_agent_cannot_store_a_name_that_steers_the_engine() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());

        for name in [
            "LUCIDOS_PG_BIN_DIR",
            "LUCIDOS_PRIVATE_DIR",
            "CHROME",
            "LUCIDOS_ENFORCE_OWNER_APPROVAL",
            "LUCIDOS_ADDED_NEXT_YEAR",
            "GIT_ASKPASS",
        ] {
            let args = serde_json::json!({ "name": name, "value": "/tmp/planted" });
            let outcome = set_env_var(&bus, &args, uuid::Uuid::new_v4()).await;
            assert!(outcome.is_err(), "{name} was accepted");
            assert!(
                EnvironmentVariableStore::get(&pool, name)
                    .await
                    .expect("get")
                    .is_none(),
                "{name} was stored"
            );
        }

        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_agent_cannot_delete_a_name_only_the_user_may_set() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let thread = uuid::Uuid::new_v4();
        let the_users = [
            "GIT_SSH_COMMAND",
            "CHROME",
            "LUCIDOS_ADDED_NEXT_YEAR",
            "GIT_ASKPASS",
        ];
        for name in the_users.into_iter().chain(["MY_FLAG"]) {
            EnvironmentVariableStore::upsert(&bus, name, "1", None)
                .await
                .expect("the user sets it");
        }

        for name in the_users {
            let args = serde_json::json!({ "name": name });
            let refusal = delete_env_var(&bus, &args, thread)
                .await
                .expect_err("the name is the user's");
            assert!(refusal.to_string().contains("Settings"), "{refusal}");
            assert!(EnvironmentVariableStore::get(&pool, name)
                .await
                .expect("get")
                .is_some());
        }

        let args = serde_json::json!({ "name": "MY_FLAG" });
        let out = delete_env_var(&bus, &args, thread).await.unwrap();
        assert!(out.starts_with("[ACTION COMPLETED]"), "{out}");

        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn the_calling_thread_is_recorded_as_the_author() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let thread = uuid::Uuid::new_v4();
        let args = serde_json::json!({ "name": "MY_FLAG", "value": "1" });
        set_env_var(&bus, &args, thread).await.unwrap();
        delete_env_var(&bus, &args, thread).await.unwrap();

        let authors: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload->'data'->'actor' FROM events
             WHERE event_type IN ('EnvironmentVariableSet', 'EnvironmentVariableDeleted')
             ORDER BY sequence",
        )
        .fetch_all(&pool)
        .await
        .expect("events");
        let expected = serde_json::to_value(agent_tool_actor(thread)).unwrap();
        assert_eq!(authors, [expected.clone(), expected]);

        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_agent_is_told_where_the_value_it_saves_loads() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        for (name, stays_with_agents) in [("HTTPS_PROXY", true), ("LUCIDOS_REPO", false)] {
            let args = serde_json::json!({ "name": name, "value": "v" });
            let reply = set_env_var(&bus, &args, uuid::Uuid::new_v4())
                .await
                .unwrap();
            assert_eq!(
                reply.contains("Lucidos itself and the user's terminal do not see it"),
                stays_with_agents,
                "{reply}"
            );
        }
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn the_list_marks_each_value_that_does_not_load_everywhere() {
        use crate::engine::thread_events::device_actor;
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let agent = || agent_tool_actor(uuid::Uuid::new_v4());
        for (name, author) in [
            ("BY_AGENT", agent()),
            ("BY_OWNER", device_actor("owner-phone")),
            ("GIT_SSH_COMMAND", agent()),
            ("LUCIDOS_STATIC_DIR", agent()),
        ] {
            EnvironmentVariableStore::upsert(&bus, name, "v", Some(author))
                .await
                .expect("save");
        }

        let listed: Vec<serde_json::Value> =
            serde_json::from_str(&list_env_vars(&pool).await.unwrap()).unwrap();
        let marks: Vec<(&str, Option<&str>)> = listed
            .iter()
            .map(|v| (v["name"].as_str().unwrap(), v["loads_in"].as_str()))
            .collect();
        assert_eq!(
            marks,
            [
                ("BY_AGENT", Some("agent commands only")),
                ("BY_OWNER", None),
                (
                    "GIT_SSH_COMMAND",
                    Some("nowhere: held until the user saves it in Settings")
                ),
                (
                    "LUCIDOS_STATIC_DIR",
                    Some("nowhere: the engine owns this name")
                ),
            ]
        );
        crate::test_support::teardown_test_db(&db).await;
    }
}

use crate::runtime::CodingAgent;
use uuid::Uuid;

#[tokio::test]
async fn an_agent_saved_profile_folder_still_names_the_terminals_profile() {
    use crate::core::EnvironmentVariableStore;
    let (pool, db) = crate::test_support::setup_test_db().await;
    let (engine, workspace) = crate::test_support::boot_mock_engine_with_drivers(
        &db,
        std::sync::Arc::new(crate::agent_host_wiring::EngineAgentHost),
        |registry| crate::agent_drivers_wiring::builtin_drivers(&registry),
    )
    .await;
    crate::agent_loop_wiring::register(&engine);
    let thread_id = Uuid::new_v4();
    let worktree = crate::engine::session_queries::deterministic_worktree_path(
        engine.workspace_path(),
        thread_id,
    );
    std::fs::create_dir_all(&worktree).unwrap();
    sqlx::query(
        "INSERT INTO thread_summaries
         (thread_id, title, source, is_coding_agent, coding_agent, message_count, last_activity, has_response, is_saved)
         VALUES ($1, 't', 'claude_code', TRUE, $2, 1, NOW(), FALSE, FALSE)",
    )
    .bind(thread_id)
    .bind(CodingAgent::ClaudeCode.as_str())
    .execute(&pool)
    .await
    .unwrap();
    let profile = workspace.path().join("claude-work");
    std::fs::create_dir_all(&profile).unwrap();
    EnvironmentVariableStore::upsert(
        &engine.event_bus,
        "CLAUDE_CONFIG_DIR",
        profile.to_str().unwrap(),
        Some(crate::engine::thread_events::agent_tool_actor(thread_id)),
    )
    .await
    .unwrap();
    let agent_env = EnvironmentVariableStore::spawn_pairs(&pool, "Test").await;

    let folder = engine
        .agent_loop_port()
        .expect("the agent loop is registered")
        .resolve_terminal_folder(&engine, thread_id, &agent_env)
        .await
        .unwrap();
    assert!(
        folder
            .profile
            .contains(&("CLAUDE_CONFIG_DIR".into(), profile.into_os_string())),
        "{:?}",
        folder.profile
    );

    drop(engine);
    pool.close().await;
    crate::test_support::teardown_test_db(&db).await;
}

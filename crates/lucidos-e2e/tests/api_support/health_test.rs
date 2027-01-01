use crate::support::{base_url, db_url, http_client};

#[tokio::test]
async fn boot_records_the_recovery_stage_timings_before_serving() {
    http_client()
        .get(format!("{}/api/v1/health", base_url()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let boot: serde_json::Value = sqlx::query_scalar(
        "SELECT payload->'data' FROM events WHERE event_type = 'EngineBootCompleted' \
         AND sequence > (SELECT MAX(sequence) FROM events \
                         WHERE event_type = 'EngineVersionActivated') \
         ORDER BY sequence DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("the running engine persisted a boot report before serving");

    let stages = boot["stages"].as_array().expect("ordered stage list");
    let names: Vec<_> = stages
        .iter()
        .map(|stage| stage["name"].as_str().unwrap())
        .collect();
    for name in [
        "worktree recovery",
        "switch resumes",
        "scheduler preparation",
    ] {
        let index = names.iter().position(|stage| *stage == name).unwrap();
        assert!(
            !stages[index]["substages"].as_array().unwrap().is_empty(),
            "{name}"
        );
    }
    assert_eq!(names.last(), Some(&"router"));
    let sum: u64 = stages
        .iter()
        .map(|stage| stage["duration_ms"].as_u64().unwrap())
        .sum();
    let total = boot["total_ms"].as_u64().unwrap();
    assert!((sum..sum + stages.len() as u64).contains(&total), "{boot}");
    assert!(total < 30_000, "seeded engine boot exceeded 30 s: {boot}");
}

#[tokio::test]
async fn health_returns_ok() {
    let client = http_client();
    let url = format!("{}/api/v1/health", base_url());

    let resp = client
        .get(&url)
        .send()
        .await
        .expect("Health request failed");
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.expect("Invalid JSON");
    assert_eq!(body["status"], "ok");
    assert!(body["workspace"].is_string());
    assert!(body["workspace_path"].is_string());
    assert!(body["engine_version"].is_string());
    assert_eq!(
        body["release"],
        include_str!("../../../../RELEASE").trim_ascii_end()
    );
}

#[tokio::test]
async fn health_has_expected_fields() {
    let client = http_client();
    let url = format!("{}/api/v1/health", base_url());

    let body: serde_json::Value = client
        .get(&url)
        .send()
        .await
        .expect("Health request failed")
        .json()
        .await
        .expect("Invalid JSON");

    for field in &[
        "status",
        "workspace",
        "workspace_path",
        "started_at",
        "engine_version",
        "release",
        "release_dirty",
        "packaged",
        "database_reachable",
        "database_pool_exhausted",
    ] {
        assert!(
            body.get(field).is_some() && !body[field].is_null(),
            "Missing field: {field}"
        );
    }
    assert_eq!(
        body["packaged"], false,
        "e2e engine is not a packaged build"
    );
    assert_eq!(
        body["database_reachable"], true,
        "a booted e2e engine can reach its database"
    );
    let sandbox = &body["agent_sandbox_unavailable"];
    assert!(
        body.get("agent_sandbox_unavailable").is_some()
            && (sandbox.is_null() || sandbox.is_string()),
        "agent_sandbox_unavailable must be null or a reason, got {sandbox}"
    );
    let unguarded = &body["agent_sandbox_truncation_unguarded"];
    assert!(
        unguarded.is_boolean(),
        "agent_sandbox_truncation_unguarded must be a bool, got {unguarded}"
    );
    let metadata = &body["agent_sandbox_metadata_unguarded"];
    assert!(
        metadata.is_boolean(),
        "agent_sandbox_metadata_unguarded must be a bool, got {metadata}"
    );
    let apparmor = body
        .get("agent_sandbox_apparmor")
        .expect("AppArmor health field");
    if !apparmor.is_null() {
        assert_eq!(metadata, true);
        assert!(apparmor["executable"].is_string() || apparmor["executable"].is_null());
        match apparmor["kind"].as_str() {
            Some("missing-profile") => {
                let profile = &apparmor["profile"];
                if !profile.is_null() {
                    assert!(profile["filename"]
                        .as_str()
                        .unwrap()
                        .starts_with("lucidos-engine-source-"));
                    assert!(profile["text"].as_str().unwrap().contains("userns,"));
                }
            }
            Some("profile-denied") => {
                assert!(apparmor["profile"].is_string());
                assert!(apparmor["step"].is_string());
            }
            _ => panic!("unknown AppArmor advice: {apparmor}"),
        }
    }
    let docker = &body["agent_sandbox_docker_reachable"];
    assert!(
        docker.is_boolean(),
        "agent_sandbox_docker_reachable must be a bool, got {docker}"
    );
}

#[tokio::test]
async fn legacy_claude_code_commands_alias_matches_coding_agents() {
    let client = http_client();
    let canonical = client
        .get(format!("{}/api/v1/coding-agents/commands", base_url()))
        .send()
        .await
        .expect("canonical /coding-agents/commands request failed");
    assert_eq!(canonical.status(), 200);
    let canonical_json: serde_json::Value = canonical.json().await.expect("canonical JSON");

    let legacy = client
        .get(format!("{}/api/v1/claude-code/commands", base_url()))
        .send()
        .await
        .expect("legacy /claude-code/commands request failed");
    assert_eq!(legacy.status(), 200);
    let legacy_json: serde_json::Value = legacy.json().await.expect("legacy JSON");

    assert_eq!(
        legacy_json, canonical_json,
        "legacy /api/v1/claude-code/commands alias must match /api/v1/coding-agents/commands"
    );
}

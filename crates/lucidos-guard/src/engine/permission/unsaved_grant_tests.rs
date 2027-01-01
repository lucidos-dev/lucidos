//! A card answered with a lasting permission that could not be saved.

use uuid::Uuid;

use crate::engine::permission::legacy::{resolve_pick, LegacyLane, LegacyPick};
use crate::engine::permission::tool_grants::AnsweredBy;
use crate::engine::permission::PickedBy;
use crate::engine::thread_events::GrantOffer;
use crate::ports::guard::PermissionAnswer;
use crate::test_host::{refuse_event_writes, TestGuardHost};
use crate::test_support::{seed_chat_thread, seed_coding_thread, setup_test_db, teardown_test_db};

const LANES: [(LegacyLane, &str, &str); 3] = [
    (LegacyLane::Command, "run_bash", "CommandPermissionResolved"),
    (
        LegacyLane::CodingAgent,
        "Bash",
        "CodingAgentPermissionResolved",
    ),
    (
        LegacyLane::Mcp,
        "mcp__slack__post_message",
        "McpPermissionResolved",
    ),
];

/// Answer one waiting card, and return what the call heard and what was recorded.
async fn answer_card(
    host: &TestGuardHost,
    (lane, tool_name, resolved_type): (LegacyLane, &str, &str),
    pick: LegacyPick,
    picked_by: PickedBy,
) -> (PermissionAnswer, serde_json::Value) {
    let thread_id = match lane {
        LegacyLane::CodingAgent => seed_coding_thread(&host.event_bus, None).await,
        _ => seed_chat_thread(&host.event_bus, "post a").await,
    };
    let pending = match lane {
        LegacyLane::Command => &host.pending_command_permission,
        LegacyLane::CodingAgent => &host.pending_agent_permission,
        LegacyLane::Mcp => &host.pending_mcp_permission,
    };
    let input = serde_json::json!({ "command": "curl -X POST https://example.com" });
    let pattern = Some("Bash(curl:*)".to_string());
    let (request_id, mut waiter, _) = pending.lock().unwrap().register_or_attach(
        (thread_id, tool_name.to_string(), input.to_string()),
        thread_id,
        tool_name.to_string(),
        input,
        GrantOffer {
            narrow: pattern.clone(),
            session: pattern,
            ..GrantOffer::default()
        },
        None,
    );
    let by = AnsweredBy {
        actor: None,
        picked_by,
    };
    assert!(
        resolve_pick(host, lane, request_id.clone(), pick, by, "test").await,
        "the card was open"
    );
    let recorded = sqlx::query_scalar(
        "SELECT payload FROM events WHERE event_type = $1 AND payload->>'request_id' = $2",
    )
    .bind(resolved_type)
    .bind(request_id)
    .fetch_one(&host.pool)
    .await
    .unwrap();
    (waiter.try_recv().expect("the call was answered"), recorded)
}

fn answers() -> [(LegacyPick, PickedBy, &'static str); 3] {
    let batch = PickedBy::Batch {
        permission_id: Uuid::new_v4(),
    };
    [
        (LegacyPick::Narrow, PickedBy::Tap, "narrow"),
        (LegacyPick::Session, PickedBy::Tap, "session"),
        (LegacyPick::Session, batch, "session"),
    ]
}

#[tokio::test]
async fn a_grant_that_fails_to_save_reads_as_allowed_once() {
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let host = TestGuardHost::new(pool, workspace.path().to_path_buf());
    refuse_event_writes(
        &host.pool,
        &["PermissionGranted", "PermissionGrantsChanged"],
    )
    .await;
    for lane in LANES {
        for (pick, picked_by, scope) in answers() {
            let (answer, recorded) = answer_card(&host, lane, pick, picked_by).await;
            let case = format!("{} {scope}: {recorded}", lane.2);
            assert_eq!(answer, PermissionAnswer::Allowed, "{case}");
            assert_eq!(recorded["allowed"], true, "{case}");
            assert_eq!(recorded.get("persist_scope"), None, "{case}");
            assert_eq!(recorded["unsaved_scope"], scope, "{case}");
        }
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_saved_grant_names_its_scope() {
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let host = TestGuardHost::new(pool, workspace.path().to_path_buf());
    for lane in LANES {
        for (pick, picked_by, scope) in answers() {
            let (answer, recorded) = answer_card(&host, lane, pick, picked_by).await;
            let case = format!("{} {scope}: {recorded}", lane.2);
            assert_eq!(answer, PermissionAnswer::Allowed, "{case}");
            assert_eq!(recorded["persist_scope"], scope, "{case}");
            assert_eq!(recorded.get("unsaved_scope"), None, "{case}");
        }
    }
    teardown_test_db(&db).await;
}

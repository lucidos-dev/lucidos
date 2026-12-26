use super::*;
use crate::api::permission_requests::test_fixtures::{agent_thread, answer_and_tap, ask_prepared};
use crate::api_shared::{
    actor::{answering_actor_with_mode, OwnerApprovalMode},
    gateway_stamp::test_support::{stamped_device_headers, stamped_owner_approval_headers},
};
use crate::core::{
    secret_store::{OAuthAccessToken, Secret},
    store::EventHistoryStamp,
};
use crate::engine::{
    permission::menu::ALLOW_ONCE_LABEL,
    projection_checkpoint::{Operation, ProjectionCheckpoints},
};
use lucidos_gateway_stamp::owner_approval::{OwnerApprovalBinding, OwnerApprovalCardKind};
use serde_json::{json, Value};

async fn response_json(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

async fn approve(bus: &EventBus, caller: Uuid, response: Response) {
    let body = response_json(response, StatusCode::FORBIDDEN).await;
    let card = ask_prepared(bus, caller, body["request_id"].as_str().unwrap()).await;
    assert_eq!(card.labels(), [ALLOW_ONCE_LABEL, "Don't allow"]);
    let answer = card.pick(ALLOW_ONCE_LABEL);
    let binding = OwnerApprovalBinding {
        card_kind: OwnerApprovalCardKind::AnswerQuestion,
        thread_id: &caller.to_string(),
        card_or_request_id: &card.tool_use_id,
        decision: &answer.canonical_approval_decision(),
        persist_scope: "",
        always_deny: false,
    };
    // Even the runtime rollback mode must not admit a cookie-only answer.
    let headers = stamped_device_headers("owner-phone");
    let refusal = answering_actor_with_mode(
        bus.pool(),
        bus,
        &headers,
        caller,
        &card.tool_use_id,
        &answer,
        OwnerApprovalMode::DualSupport,
    )
    .await
    .unwrap_err();
    assert_eq!(refusal.status, StatusCode::FORBIDDEN);
    let signed = stamped_owner_approval_headers("owner-phone", "ak_repair_fixture", &binding);
    assert!(answering_actor_with_mode(
        bus.pool(),
        bus,
        &signed,
        caller,
        &card.tool_use_id,
        &answer,
        OwnerApprovalMode::DualSupport
    )
    .await
    .unwrap()
    .is_some());
    assert!(matches!(
        answer_and_tap(bus, caller, &card, answer).await,
        crate::engine::permission::Resolution::Granted(_)
    ));
}

#[tokio::test]
async fn oauth_history_repair_requires_a_verified_exact_once_grant_and_invalidates_old_checkpoints()
{
    let (pool, db) = crate::test_support::setup_test_db().await;
    let (bus, _) = EventBus::new(pool.clone());
    let caller = agent_thread(&bus).await;
    let target = agent_thread(&bus).await;
    let secret = "fixture-approval-access-value";
    sqlx::query(
        "INSERT INTO oauth_accounts (provider, access_token, scopes) VALUES ('fixture', $1, '')",
    )
    .bind(Secret::<OAuthAccessToken>::new(secret))
    .execute(&pool)
    .await
    .unwrap();
    let seq: i64 = sqlx::query_scalar("INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) VALUES (gen_random_uuid(), 'MessageReceived', $1, $2, 'thread', $3) RETURNING sequence")
        .bind(json!({"text":secret})).bind(target).bind(target.to_string()).fetch_one(&pool).await.unwrap();
    let selected = RepairSelection::new(target, seq, seq).unwrap();
    let checkpoint = ProjectionCheckpoints::default();
    let before = EventHistoryStamp::read(&pool).await.unwrap();
    let sealed = checkpoint
        .transform(
            before.clone(),
            "fixture-trigger",
            Operation::Seal,
            "older projection",
        )
        .unwrap();

    assert!(permission_requests::calling_agent_thread(&HeaderMap::new()).is_err());
    let request: Request = serde_json::from_value(json!({
        "expected_workspace_id":"fixture", "thread_id":target, "first_sequence":seq, "last_sequence":seq
    })).unwrap();
    let wrong_workspace = run_selection(&bus, caller, "other", request.clone())
        .await
        .unwrap_err();
    assert_eq!(wrong_workspace.status, StatusCode::CONFLICT);
    let response = run_selection(&bus, caller, "fixture", request.clone())
        .await
        .unwrap();
    approve(&bus, caller, response).await;

    // Different bounds, thread, mode, or workspace cannot spend the dry-run approval.
    for ask in [
        permission_requests::oauth_history_repair_ask("fixture", selected, RepairMode::Apply),
        permission_requests::oauth_history_repair_ask("other", selected, RepairMode::DryRun),
        permission_requests::oauth_history_repair_ask(
            "fixture",
            RepairSelection::new(target, seq, seq + 1).unwrap(),
            RepairMode::DryRun,
        ),
        permission_requests::oauth_history_repair_ask(
            "fixture",
            RepairSelection::new(caller, seq, seq).unwrap(),
            RepairMode::DryRun,
        ),
    ] {
        assert!(find_grant(&bus, caller, &ask).await.unwrap().is_none());
    }
    let dry =
        permission_requests::oauth_history_repair_ask("fixture", selected, RepairMode::DryRun);
    assert!(find_grant(&bus, target, &dry).await.unwrap().is_none());
    let permit = find_grant(&bus, caller, &dry).await.unwrap().unwrap();
    let report = response_json(
        run_selection(&bus, caller, "fixture", request.clone())
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(report["matched_events"], 1);
    assert_eq!(report["changed_events"], 0);
    assert_eq!(report["preview_changed"], false);
    assert!(!report.to_string().contains(secret));
    assert_eq!(EventHistoryStamp::read(&pool).await.unwrap(), before);
    assert!(checkpoint
        .transform(before, "fixture-trigger", Operation::Open, &sealed)
        .is_some());
    assert!(!spend(&bus, &permit).await);
    assert!(find_grant(&bus, caller, &dry).await.unwrap().is_none());

    let apply = Request {
        apply: true,
        ..request
    };
    let response = run_selection(&bus, caller, "fixture", apply.clone())
        .await
        .unwrap();
    approve(&bus, caller, response).await;
    let report = response_json(
        run_selection(&bus, caller, "fixture", apply.clone())
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(report["changed_events"], 1);
    assert!(!report.to_string().contains(secret));
    let after = EventHistoryStamp::read(&pool).await.unwrap();
    assert!(checkpoint
        .transform(after, "fixture-trigger", Operation::Open, &sealed)
        .is_none());
    assert_eq!(
        run_selection(&bus, caller, "fixture", apply)
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    drop(bus);
    pool.close().await;
    crate::test_support::teardown_test_db(&db).await;
}

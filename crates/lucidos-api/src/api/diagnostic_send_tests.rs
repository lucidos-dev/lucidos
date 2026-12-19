use super::*;
use crate::api::permission_requests::test_fixtures::{
    agent_headers, agent_thread, answer_and_tap, ask_prepared, owner_device,
};
use crate::core::subprocess_origin::{mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN};
use crate::engine::event_bus::EventBus;
use crate::engine::permission::{menu::ALLOW_ONCE_LABEL, resolve_answer, PickedBy, Resolution};
use crate::test_support::setup_test_db;

#[tokio::test]
async fn diagnostic_send_requires_a_gateway_managed_engine_without_rollout_hold() {
    use crate::api::permission_requests::tests::permission_test_state;
    use crate::test_support::{boot_mock_engine, teardown_test_db};
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    // Other tests install a process-wide gateway stamp authority.
    if !crate::test_support::in_engine_child(
        "api::diagnostic_send::tests::diagnostic_send_requires_a_gateway_managed_engine_without_rollout_hold",
    )
    .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let caller = agent_thread(&engine.event_bus).await;
    let state = permission_test_state(engine.clone(), workspace.path().to_owned()).await;
    let mut request = Request::post("/diagnostic-bundles/send")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"destination":{"kind":"workspace","workspace":"target"}}"#,
        ))
        .unwrap();
    request.headers_mut().extend(agent_headers(Some(caller)));
    let test_router = Router::new()
        .route(
            "/diagnostic-bundles/send",
            post(
                |State(state): State<AppState>,
                 headers: HeaderMap,
                 Json(req): Json<AgentRequest>| async move {
                    send_with(state, headers, req, None, None).await
                },
            ),
        )
        .with_state(state);
    let response = test_router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        value["error"],
        "Diagnostic sends require a gateway-managed engine"
    );

    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn paired_agent_retry_must_resolve_to_the_original_pairing_id() {
    let pair = |id: &str| {
        vec![RemotePairing {
            name: "office".into(),
            pairing_id: id.into(),
        }]
    };
    assert_eq!(
        pin_pairing(pair("original"), "office", None).unwrap(),
        "original"
    );
    assert_eq!(
        pin_pairing(pair("original"), "office", Some("original")).unwrap(),
        "original"
    );
    assert!(pin_pairing(pair("replacement"), "office", Some("original")).is_err());
    assert!(pin_pairing(Vec::new(), "office", Some("original")).is_err());
    // The initial CLI request carries only the alias; the exact request sent to
    // the gateway always carries the ID resolved by the source engine.
    let initial: AgentRequest = serde_json::from_str(
        r#"{"destination":{"kind":"paired-workspace","workspace":"receiver","pairing":"office"}}"#,
    )
    .unwrap();
    assert!(matches!(
        initial.destination,
        ReportDestination::PairedWorkspace {
            pairing_id: None,
            ..
        }
    ));
}

#[tokio::test]
async fn diagnostic_send_needs_one_owner_tap_for_the_exact_destination() {
    let (pool, _db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let caller = agent_thread(&bus).await;
    let other = agent_thread(&bus).await;
    let request = |workspace: &str, pairing_id: &str| ReportRequest {
        source: "source".into(),
        destination: ReportDestination::PairedWorkspace {
            pairing: "office".into(),
            workspace: workspace.into(),
            pairing_id: pairing_id.into(),
        },
        context: None,
        note: None,
    };
    let exact = request("receiver", "original");
    let changed = request("other", "original");
    let replaced = request("receiver", "replacement");
    assert_eq!(
        exact.destination.consent(false),
        replaced.destination.consent(false)
    );
    let exact_body = serde_json::to_vec(&exact).unwrap();
    let changed_body = serde_json::to_vec(&changed).unwrap();
    let replaced_body = serde_json::to_vec(&replaced).unwrap();
    assert!(calling_thread(&pool, &HeaderMap::new()).await.is_err());
    let mut trigger = agent_headers(Some(caller));
    let token = mint_agent_origin_token(Some(caller), 0, Some("scheduled")).unwrap();
    trigger.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
    assert!(calling_thread(&pool, &trigger).await.is_err());
    assert_eq!(
        calling_thread(&pool, &agent_headers(Some(caller)))
            .await
            .unwrap(),
        caller
    );

    let Spent::Requested(id) = authorize(&bus, caller, &exact_body, &exact.destination)
        .await
        .unwrap()
    else {
        panic!("nothing can be sent before the owner taps");
    };
    let card = ask_prepared(&bus, caller, &id).await;
    let pick = card.pick(ALLOW_ONCE_LABEL);
    for picked_by in [
        PickedBy::Batch {
            permission_id: Uuid::new_v4(),
        },
        PickedBy::Spoken {
            message_event_id: None,
        },
    ] {
        assert_eq!(
            resolve_answer(
                &bus,
                caller,
                &card.tool_use_id,
                &card.request,
                &pick,
                Some(&owner_device()),
                picked_by,
            )
            .await
            .unwrap(),
            Resolution::Ignored
        );
    }
    let Resolution::Granted(grant) = answer_and_tap(&bus, caller, &card, pick).await else {
        panic!("the owner's own tap grants one send");
    };
    for (thread, bytes, destination) in [
        (other, &exact_body, &exact.destination),
        (caller, &changed_body, &changed.destination),
        (caller, &replaced_body, &replaced.destination),
    ] {
        assert!(matches!(
            authorize(&bus, thread, bytes, destination).await.unwrap(),
            Spent::Requested(_)
        ));
    }
    assert!(
        matches!(authorize(&bus, caller, &exact_body, &exact.destination).await.unwrap(), Spent::Allowed(Some(spent)) if spent == grant)
    );
    assert!(matches!(
        authorize(&bus, caller, &exact_body, &exact.destination)
            .await
            .unwrap(),
        Spent::Requested(_)
    ));

    sqlx::query("UPDATE thread_summaries SET trigger_id = 'scheduled' WHERE thread_id = $1")
        .bind(caller)
        .execute(&pool)
        .await
        .unwrap();
    assert!(calling_thread(&pool, &agent_headers(Some(caller)))
        .await
        .is_err());
}

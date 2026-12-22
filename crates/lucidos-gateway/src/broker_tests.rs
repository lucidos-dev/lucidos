use super::*;
use axum::body::Body;
use axum::http::{header, HeaderValue, Request};
use lucidos_gateway_base::registry::{Workspace, WorkspaceOrigin};
use tower::ServiceExt as _;

const MACHINE_MADE: [WorkspaceOrigin; 4] = [
    WorkspaceOrigin::Agent,
    WorkspaceOrigin::Demo,
    WorkspaceOrigin::Eval,
    WorkspaceOrigin::E2e,
];
const PROTECTED: [WorkspaceOrigin; 2] = [WorkspaceOrigin::User, WorkspaceOrigin::Unknown];

fn caller() -> CreatedBy {
    CreatedBy {
        workspace_id: "dev".into(),
        thread_id: "thread-1".into(),
    }
}

fn workspace(id: &str, origin: WorkspaceOrigin) -> Workspace {
    let mut ws = Workspace::gateway_provisioned(id.into(), id.into(), 9100);
    ws.cleanup.origin = origin;
    ws
}

fn state() -> (tempfile::TempDir, GatewayState) {
    let temp = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
    (temp, state)
}

enum Caller {
    Engine,
    Agent,
    Device,
}

async fn call(
    state: &GatewayState,
    caller: Caller,
    uri: &str,
    body: Value,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    match caller {
        Caller::Engine => {
            request
                .extensions_mut()
                .insert(auth::AuthenticatedLocalProcess);
        }
        Caller::Agent => {
            request
                .extensions_mut()
                .insert(auth::AuthenticatedLocalProcess);
            request.headers_mut().insert(
                auth::HEADER_AGENT_ORIGIN_TOKEN,
                HeaderValue::from_static("subprocess"),
            );
        }
        Caller::Device => {
            request.extensions_mut().insert(auth::AuthenticatedDevice {
                id: "device-1".into(),
                label: "My iPhone".into(),
            });
        }
    }
    let response = crate::control::router()
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn registered(state: &GatewayState, id: &str) -> Option<Workspace> {
    state.registry_snapshot_for_test().get(id).cloned()
}

#[tokio::test]
async fn only_a_local_engine_reaches_the_broker() {
    let (_temp, state) = state();
    state.register_for_test(workspace("fixture", WorkspaceOrigin::Unknown));
    for who in [Caller::Agent, Caller::Device] {
        let (status, _) = call(
            &state,
            who,
            "/broker/workspaces/fixture/classify",
            json!({"origin": "demo"}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    assert_eq!(
        registered(&state, "fixture").unwrap().cleanup.origin,
        WorkspaceOrigin::Unknown
    );
}

#[tokio::test]
async fn the_broker_has_no_restart_route() {
    let (_temp, state) = state();
    state.register_for_test(workspace("fixture", WorkspaceOrigin::Agent));
    for uri in [
        "/broker/workspaces/fixture/restart",
        "/broker/restart",
        "/broker/gateway/reload",
    ] {
        let (status, _) = call(&state, Caller::Engine, uri, json!({})).await;
        assert!(
            matches!(
                status,
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ),
            "{uri} answered {status}"
        );
    }
}

#[tokio::test]
async fn delete_refuses_a_user_or_unknown_workspace_and_leaves_it() {
    let (_temp, state) = state();
    for origin in PROTECTED {
        let id = format!("ws-{origin:?}").to_lowercase();
        state.register_for_test(workspace(&id, origin));
        let (status, body) = call(
            &state,
            Caller::Engine,
            &format!("/broker/workspaces/{id}/delete"),
            json!({"caller": caller()}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(body.contains("origin agent, demo, eval or e2e"), "{body}");
        assert!(registered(&state, &id).is_some());
        assert!(!state.app_data().join("deleted").exists());
    }
}

#[test]
fn an_agent_may_delete_exactly_the_machine_made_origins() {
    for origin in MACHINE_MADE {
        let actor = crate::server::DeleteAuthority::Agent(caller())
            .authorize(&workspace("fixture", origin))
            .unwrap();
        assert_eq!(
            actor,
            lucidos_gateway_base::cleanup_audit::Actor::Agent {
                workspace_id: "dev".into(),
                thread_id: "thread-1".into(),
            }
        );
    }
    for origin in PROTECTED {
        assert!(crate::server::DeleteAuthority::Agent(caller())
            .authorize(&workspace("fixture", origin))
            .is_err());
    }
    let err = crate::server::DeleteAuthority::Agent(caller())
        .authorize(&workspace("dev", WorkspaceOrigin::Agent))
        .unwrap_err();
    assert!(err.message().contains("calling workspace"));
}

#[tokio::test]
async fn trash_restore_refuses_a_protected_entry_before_touching_it() {
    for origin in PROTECTED.into_iter().chain(MACHINE_MADE) {
        let (temp, state) = state();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let (entry, root) = lucidos_gateway_storage::trash::Entry::prepare(
            &state.app_data().join("deleted"),
            &workspace("fixture", origin),
            source,
            |_| Ok(()),
        )
        .unwrap();
        entry.save(&root).unwrap();
        let id = root.file_name().unwrap().to_str().unwrap().to_owned();
        let (status, body) = call(
            &state,
            Caller::Engine,
            &format!("/broker/trash/{id}/restore"),
            json!({"caller": caller()}),
        )
        .await;
        if origin.is_machine_made() {
            assert_ne!(status, StatusCode::FORBIDDEN, "{origin:?}: {body}");
        } else {
            assert_eq!(status, StatusCode::FORBIDDEN, "{origin:?}: {body}");
            assert!(root.join("entry.json").exists());
        }
    }
}

#[tokio::test]
async fn trash_restore_refuses_a_folder_or_database_entry() {
    let (_temp, state) = state();
    let (status, _) = call(
        &state,
        Caller::Engine,
        "/broker/trash/database-abc/restore",
        json!({"caller": caller()}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn classify_moves_only_an_unknown_entry() {
    let (_temp, state) = state();
    state.register_for_test(workspace("legacy", WorkspaceOrigin::Unknown));
    state.register_for_test(workspace("mine", WorkspaceOrigin::User));
    let classify = |id: &'static str, origin: &'static str| {
        let state = state.clone();
        async move {
            call(
                &state,
                Caller::Engine,
                &format!("/broker/workspaces/{id}/classify"),
                json!({ "origin": origin }),
            )
            .await
            .0
        }
    };
    assert_eq!(classify("legacy", "unknown").await, StatusCode::BAD_REQUEST);
    assert_eq!(classify("legacy", "demo").await, StatusCode::NO_CONTENT);
    assert_eq!(
        registered(&state, "legacy").unwrap().cleanup.origin,
        WorkspaceOrigin::Demo
    );
    assert_eq!(classify("legacy", "user").await, StatusCode::CONFLICT);
    assert_eq!(classify("mine", "demo").await, StatusCode::CONFLICT);
    assert_eq!(
        registered(&state, "mine").unwrap().cleanup.origin,
        WorkspaceOrigin::User
    );
    let saved =
        lucidos_gateway_base::registry::Registry::load(&state.registry_path_for_test()).unwrap();
    assert_eq!(
        saved.get("legacy").unwrap().cleanup.origin,
        WorkspaceOrigin::Demo
    );
}

#[test]
fn a_broker_create_is_stamped_agent_made_with_its_creator_and_autostart_off() {
    let (_temp, state) = state();
    let ws = state
        .reserve_new_workspace("Fixture One", Some("fixture-one"), |ws| {
            ws.agent_made(false, caller())
        })
        .unwrap();
    let saved = registered(&state, "fixture-one").unwrap();
    assert_eq!(saved, ws);
    assert_eq!(saved.cleanup.origin, WorkspaceOrigin::Agent);
    assert!(saved.cleanup.ephemeral);
    assert_eq!(saved.cleanup.created_by, Some(caller()));
    assert!(!saved.autostart);
    let listed = crate::stack::WorkspaceStatus::without_engine(
        &saved,
        Default::default(),
        crate::stack::Health::Unhealthy,
        None,
    );
    let listed = serde_json::to_value(listed).unwrap();
    assert_eq!(listed["created_by"]["workspace_id"], caller().workspace_id);
    assert_eq!(listed["created_by"]["thread_id"], caller().thread_id);
}

#[test]
fn a_broker_create_refuses_a_taken_slug_or_name_rather_than_suffixing() {
    let (_temp, state) = state();
    state.register_for_test(workspace("taken", WorkspaceOrigin::User));
    let stamp = |ws: Workspace| ws.agent_made(false, caller());
    let slug = state
        .reserve_new_workspace("Fresh name", Some("taken"), stamp)
        .unwrap_err();
    assert_eq!(slug.into_response().status(), StatusCode::CONFLICT);
    let name = state
        .reserve_new_workspace("taken", Some("fresh"), stamp)
        .unwrap_err();
    assert_eq!(name.into_response().status(), StatusCode::CONFLICT);
    let invalid = state
        .reserve_new_workspace("Fresh", Some("Not A Slug"), stamp)
        .unwrap_err();
    assert_eq!(invalid.into_response().status(), StatusCode::BAD_REQUEST);
    assert!(registered(&state, "taken-2").is_none());
    assert!(registered(&state, "fresh").is_none());
}

use axum::response::IntoResponse as _;

#[tokio::test]
async fn device_sessions_require_a_machine_made_workspace_key_and_local_engine() {
    let (_temp, state) = state();
    for origin in PROTECTED.into_iter().chain(MACHINE_MADE) {
        let id = format!(
            "session-{}",
            serde_json::to_value(origin).unwrap().as_str().unwrap()
        );
        state.register_for_test(workspace(&id, origin));
        state.set_stamp_key_for_test(&id, lucidos_gateway_stamp::StampKey::generate().unwrap());
        let path = format!("/broker/workspaces/{id}/device-session");
        let body = json!({"caller": caller(), "device_id": "direct-device"});
        for who in [Caller::Agent, Caller::Device] {
            assert_eq!(
                call(&state, who, &path, body.clone()).await.0,
                StatusCode::FORBIDDEN
            );
        }
        let (status, response) = call(&state, Caller::Engine, &path, body).await;
        if origin.is_machine_made() {
            assert_eq!(status, StatusCode::OK, "{response}");
            let response: Value = serde_json::from_str(&response).unwrap();
            let now = lucidos_gateway_stamp::now_unix();
            assert!(state.stamp_key(&id).unwrap().verify_session(
                response["session"].as_str().unwrap(),
                &id,
                "direct-device",
                now,
            ));
        } else {
            assert_eq!(status, StatusCode::FORBIDDEN);
        }
    }
    state.register_for_test(workspace("keyless", WorkspaceOrigin::Demo));
    let (status, _) = call(
        &state,
        Caller::Engine,
        "/broker/workspaces/keyless/device-session",
        json!({"caller": caller(), "device_id": "direct-device"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn device_sessions_reject_invalid_lifetimes_and_unknown_workspaces() {
    let (_temp, state) = state();
    state.register_for_test(workspace("fixture", WorkspaceOrigin::Demo));
    state.set_stamp_key_for_test(
        "fixture",
        lucidos_gateway_stamp::StampKey::generate().unwrap(),
    );
    for device in [
        "page` **different scope**",
        "page\nother",
        "page\tother",
        "page\u{202e}",
    ] {
        let (status, _) = call(
            &state,
            Caller::Engine,
            "/broker/workspaces/fixture/device-session",
            json!({"caller": caller(), "device_id": device}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    for ttl in [0, lucidos_gateway_stamp::MAX_SESSION_SECS + 1, u64::MAX] {
        let (status, _) = call(
            &state,
            Caller::Engine,
            "/broker/workspaces/fixture/device-session",
            json!({"caller": caller(), "device_id": "direct-device", "ttl_secs": ttl}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, _) = call(
        &state,
        Caller::Engine,
        "/broker/workspaces/missing/device-session",
        json!({"caller": caller(), "device_id": "direct-device"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn device_sessions_refuse_the_relay_namespace_before_any_device_arrives() {
    let (_temp, state) = state();
    state.register_for_test(workspace("fixture", WorkspaceOrigin::Demo));
    state.set_stamp_key_for_test(
        "fixture",
        lucidos_gateway_stamp::StampKey::generate().unwrap(),
    );
    let device = crate::relay::namespaced_device_id("fixture-pairing", "fixture-phone");
    for check_only in [true, false] {
        let (status, body) = call(
            &state,
            Caller::Engine,
            "/broker/workspaces/fixture/device-session",
            json!({"caller": caller(), "device_id": device, "check_only": check_only}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body["reason"],
            lucidos_gateway_constants::DEVICE_SESSION_OWNER_DEVICE
        );
        assert_eq!(body["changed"], false);
        assert!(body.get("session").is_none());
    }
}

#[tokio::test]
async fn device_session_refuses_a_paired_device_even_after_a_successful_check() {
    let (_temp, state) = state();
    state.register_for_test(workspace("fixture", WorkspaceOrigin::Demo));
    state.set_stamp_key_for_test(
        "fixture",
        lucidos_gateway_stamp::StampKey::generate().unwrap(),
    );
    let code = state
        .mint_pairing(crate::pairing::PairingIntent::labelled("Fixture phone"))
        .unwrap()
        .secret;
    state
        .redeem_pairing(&code, crate::pairing::PairingChannel::Public, None, None)
        .unwrap();
    let paired = state.paired_devices().devices[0].clone();
    let device = paired.id.clone();
    state.revoke_device(&device).unwrap();
    let (status, _) = call(
        &state,
        Caller::Engine,
        "/broker/workspaces/fixture/device-session",
        json!({"caller": caller(), "device_id": device, "check_only": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    state.seed_device_for_test(paired).unwrap();
    let (status, body) = call(
        &state,
        Caller::Engine,
        "/broker/workspaces/fixture/device-session",
        json!({"caller": caller(), "device_id": device}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["reason"], "device_session_owner_device");
    assert_eq!(body["changed"], false);
}

#[tokio::test]
async fn device_session_check_signs_nothing_and_mint_rechecks_after_stop() {
    let (_temp, state) = state();
    state.register_for_test(workspace("fixture", WorkspaceOrigin::Demo));
    state.set_stamp_key_for_test(
        "fixture",
        lucidos_gateway_stamp::StampKey::generate().unwrap(),
    );
    let path = "/broker/workspaces/fixture/device-session";
    let (status, body) = call(
        &state,
        Caller::Engine,
        path,
        json!({"caller": caller(), "device_id": "page", "check_only": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("session"));
    state.stop_workspace("fixture", None).await.unwrap();
    let (status, body) = call(
        &state,
        Caller::Engine,
        path,
        json!({"caller": caller(), "device_id": "page"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["changed"],
        false
    );
}

#[tokio::test]
async fn device_session_refuses_an_unreadable_directory() {
    let (_temp, state) = state();
    state.register_for_test(workspace("fixture", WorkspaceOrigin::Demo));
    state.set_stamp_key_for_test(
        "fixture",
        lucidos_gateway_stamp::StampKey::generate().unwrap(),
    );
    state.poison_directory_for_test();
    let (status, body) = call(
        &state,
        Caller::Engine,
        "/broker/workspaces/fixture/device-session",
        json!({"caller": caller(), "device_id": "page"}),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["changed"],
        false
    );
}

#[tokio::test]
async fn delete_failure_after_the_stop_boundary_is_not_marked_unchanged() {
    let (temp, state) = state();
    let mut ws = workspace("fixture", WorkspaceOrigin::Demo);
    let dir = temp.path().join("fixture");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join(".lucidos"), "fixture obstruction").unwrap();
    ws.dir = dir.to_string_lossy().into_owned();
    state.register_for_test(ws);
    let (status, body) = call(
        &state,
        Caller::Engine,
        "/broker/workspaces/fixture/delete",
        json!({"caller": caller()}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(serde_json::from_str::<Value>(&body)
        .unwrap()
        .get("changed")
        .is_none());
}

#[tokio::test]
async fn registry_write_failure_after_a_rename_is_not_marked_unchanged() {
    let (_temp, state) = state();
    state.register_for_test(workspace("fixture", WorkspaceOrigin::Demo));
    let registry = state.app_data().join("workspaces.json");
    if registry.exists() {
        std::fs::remove_file(&registry).unwrap();
    }
    std::fs::create_dir_all(&registry).unwrap();
    let (status, body) = call(
        &state,
        Caller::Engine,
        "/workspaces/fixture/rename",
        json!({"name": "Renamed"}),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(registered(&state, "fixture").unwrap().name, "Renamed");
    assert!(serde_json::from_str::<Value>(&body)
        .unwrap()
        .get("changed")
        .is_none());
}

#[tokio::test]
async fn durable_device_session_rechecks_creator_and_origin() {
    let (_temp, state) = state();
    let mut ws = workspace("fixture", WorkspaceOrigin::Agent);
    ws.cleanup.created_by = Some(caller());
    state.register_for_test(ws.clone());
    state.set_stamp_key_for_test(
        "fixture",
        lucidos_gateway_stamp::StampKey::generate().unwrap(),
    );
    let path = "/broker/workspaces/fixture/device-session";
    let body = json!({"caller": caller(), "device_id": "page", "ttl_secs": 120,
        "creator_workspace": "dev", "check_only": true});
    let (status, response) = call(&state, Caller::Engine, path, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        serde_json::from_str::<Value>(&response).unwrap()["durable_eligible"],
        true
    );
    let mut mint = body.clone();
    mint["check_only"] = false.into();
    let (status, response) = call(&state, Caller::Engine, path, mint).await;
    assert_eq!(status, StatusCode::OK);
    let response: Value = serde_json::from_str(&response).unwrap();
    assert!(state.stamp_key("fixture").unwrap().verify_session(
        response["session"].as_str().unwrap(),
        "fixture",
        "page",
        lucidos_gateway_stamp::now_unix()
    ));
    let mut wrong_source = body.clone();
    wrong_source["creator_workspace"] = "foreign".into();
    assert_eq!(
        call(&state, Caller::Engine, path, wrong_source).await.0,
        StatusCode::FORBIDDEN
    );
    for (origin, creator) in [
        (WorkspaceOrigin::Agent, None),
        (
            WorkspaceOrigin::Agent,
            Some(CreatedBy {
                workspace_id: "foreign".into(),
                thread_id: "thread-2".into(),
            }),
        ),
        (WorkspaceOrigin::User, Some(caller())),
    ] {
        ws.cleanup.origin = origin;
        ws.cleanup.created_by = creator;
        state.replace_workspace_for_test(ws.clone());
        let mut mint = body.clone();
        mint["check_only"] = false.into();
        assert_eq!(
            call(&state, Caller::Engine, path, mint).await.0,
            StatusCode::FORBIDDEN
        );
        if origin.is_machine_made() {
            let mut exact = body.clone();
            exact.as_object_mut().unwrap().remove("creator_workspace");
            let (status, response) = call(&state, Caller::Engine, path, exact.clone()).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                serde_json::from_str::<Value>(&response).unwrap()["durable_eligible"],
                false
            );
            exact["check_only"] = false.into();
            assert_eq!(
                call(&state, Caller::Engine, path, exact).await.0,
                StatusCode::OK
            );
        }
    }
}

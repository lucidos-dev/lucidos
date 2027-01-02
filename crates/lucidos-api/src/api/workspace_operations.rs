use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{routing::post, Json, Router};
use lucidos_gateway_stamp::workspace_operation::{
    receive_route, ActBody, ActMethod, ActRequest, OperationEnvelope, OperationKind,
    RoutingRequest, SignedOperation, WorkspaceOperation,
};
use tower::ServiceExt;

use super::intelligence_ladder::{
    restore_unsent_routed_ladder_edit, routed_ladder_edit_grant, settle_routed_ladder_edit,
    RoutedLadderEdit,
};
use super::{actor, error::ApiError, AppState};
use crate::engine::thread_events::{ActorMode, RemoteStartAsk};
use lucidos_gateway_stamp::remote_start::{RemoteStart, RemoteStartSetting, HEADER_REMOTE_START};

pub(super) use crate::api_shared::{
    owning_agent, scope_owning_agent, scope_routed_origin, RoutedOrigin,
};

#[path = "workspace_operations_sql.rs"]
mod sql;

fn awaited_pairing(start: Option<RemoteStart>) -> Option<Box<RemoteStartAsk>> {
    let start = start?;
    let pairing = start.pairing?;
    (start.setting == RemoteStartSetting::Ask).then(|| {
        Box::new(RemoteStartAsk {
            pairing_id: pairing.id,
            pairing_label: pairing.label,
        })
    })
}

pub(crate) use lucidos_engine::api_shared::workspace_operations::{
    send_outbound_operation, ACK_REMOTE_START, OPERATION_NOT_SENT, REMOTE_START_STARTED,
};

fn validate_spawn_body(body: &serde_json::Map<String, serde_json::Value>) -> Result<(), ApiError> {
    const FIELDS: &[&str] = &[
        "message",
        "mode",
        "thread_id",
        "new_thread",
        "title",
        "images",
        "use_coding_agent",
        "coding_agent",
        "cc_model",
        "model",
        "reasoning_effort",
        "repo_id",
        "folder",
        "integrated",
        "caller_workspace",
        "caller_thread_id",
        "caller_event_id",
        "hook_args",
    ];
    if let Some(field) = body.keys().find(|key| !FIELDS.contains(&key.as_str())) {
        return Err(ApiError::bad_request(format!(
            "Routed spawns do not support {field}. They create new agent-attributed threads."
        )));
    }
    if body
        .get("thread_id")
        .and_then(serde_json::Value::as_str)
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .is_none()
    {
        return Err(ApiError::bad_request(
            "A routed spawn needs its new thread's preallocated UUID.",
        ));
    }
    if body
        .get("mode")
        .is_some_and(|mode| !matches!(mode.as_str(), Some("agent" | "engine")))
        || body.get("integrated").is_some_and(|value| value != false)
        || body.get("new_thread").is_some_and(|value| value != true)
    {
        return Err(ApiError::bad_request(
            "Routed spawns create new agent-attributed top-level threads.",
        ));
    }
    Ok(())
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/workspace-operations", post(outbound))
        .route("/workspace-operations/receive", post(receive_read))
        .route("/workspace-operations/receive-start", post(receive_start))
        .route("/workspace-operations/receive-act", post(receive_act))
        .layer(axum::middleware::map_response(
            |mut response: Response| async move {
                response.headers_mut().insert(
                    lucidos_gateway_stamp::workspace_operation::PROTOCOL_HEADER,
                    lucidos_gateway_stamp::workspace_operation::PROTOCOL_VERSION
                        .parse()
                        .expect("literal header value"),
                );
                response
            },
        ))
}

async fn outbound(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut request): Json<RoutingRequest>,
) -> Result<Response, ApiError> {
    let crate::core::subprocess_origin::SubprocessOrigin::Subprocess {
        source_thread_id: Some(thread),
        ..
    } = crate::core::subprocess_origin::subprocess_origin(&headers)
    else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Routing requires this engine's thread-bound origin token.",
        ));
    };
    let verdict = if let WorkspaceOperation::Spawn { body } = &mut request.operation {
        validate_spawn_body(body)?;
        let origin =
            actor::build_message_origin(&headers, ActorMode::Agent, None, None, None, None, None)
                .ok_or_else(|| ApiError::internal("The source origin is unavailable."))?;
        let verdict = crate::engine::agent_session::spawn_gate::spawn_verdict(
            &state.pool,
            &state.engine.trigger_configs,
            origin,
        )
        .await;
        super::owner_door::require_allowed_spawn(
            &verdict,
            super::workspace_calls::requests_coding_agent(body),
        )?;
        body.insert("mode".into(), "agent".into());
        verdict.to_header()
    } else {
        String::new()
    };
    let ladder_edit = match &request.operation {
        WorkspaceOperation::Act {
            request: ActRequest::IntelligenceLadderEdit { reason, .. },
        } => {
            let workspace = request
                .to
                .as_deref()
                .filter(|to| request.via.is_none() && !to.contains('@'))
                .ok_or_else(|| {
                    ApiError::bad_request(
                        "A ladder edit reaches only a machine-made workspace this one created, \
                         on this gateway.",
                    )
                })?;
            match routed_ladder_edit_grant(&state, thread, workspace, reason).await? {
                RoutedLadderEdit::Forward(once) => Some(once),
                RoutedLadderEdit::Asked(reply) => return Ok(reply),
            }
        }
        _ => None,
    };
    let reply = match send_outbound_operation(request, thread, verdict).await {
        Ok(reply) => reply,
        Err(error) => {
            if let Some(once) = ladder_edit {
                restore_unsent_routed_ladder_edit(&state, thread, once, &error).await?;
            }
            return Err(error);
        }
    };
    if let Some(once) = ladder_edit {
        settle_routed_ladder_edit(&state, thread, once, reply.status, &reply.bytes).await?;
    }
    let mut response = (reply.status, reply.bytes).into_response();
    if let Some(content_type) = reply.content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    Ok(response)
}

async fn receive_read(
    state: State<AppState>,
    headers: HeaderMap,
    Json(signed): Json<SignedOperation>,
) -> Result<Response, ApiError> {
    require_route(OperationKind::Read, &signed)?;
    receive(state, headers, signed).await
}

async fn receive_start(
    state: State<AppState>,
    headers: HeaderMap,
    Json(signed): Json<SignedOperation>,
) -> Result<Response, ApiError> {
    require_route(OperationKind::Spawn, &signed)?;
    receive(state, headers, signed).await
}

async fn receive_act(
    state: State<AppState>,
    headers: HeaderMap,
    Json(signed): Json<SignedOperation>,
) -> Result<Response, ApiError> {
    require_route(OperationKind::Act, &signed)?;
    receive(state, headers, signed).await
}

fn require_route(served: OperationKind, signed: &SignedOperation) -> Result<(), ApiError> {
    let kind = signed.envelope.request.operation.kind();
    if kind == served {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!(
            "This engine receives this operation only on /api/v1{}. The sending gateway \
             runs a different Lucidos build: restart Lucidos on that machine, then retry.",
            receive_route(kind)
        )))
    }
}

async fn receive(
    State(state): State<AppState>,
    request_headers: HeaderMap,
    signed: SignedOperation,
) -> Result<Response, ApiError> {
    let remote_start = request_headers
        .get(HEADER_REMOTE_START)
        .and_then(|value| value.to_str().ok());
    let (headers, start) = super::gateway_stamp::verify_operation(&signed, remote_start)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::FORBIDDEN,
                "The operation stamp or its remote start setting does not verify for this \
                 workspace.",
            )
        })?;
    let awaited = awaited_pairing(start);
    let envelope = signed.envelope;
    let spawned_thread = match &envelope.request.operation {
        WorkspaceOperation::Spawn { body } => {
            validate_spawn_body(body)?;
            body.get("thread_id").cloned()
        }
        WorkspaceOperation::Read { .. } => None,
        WorkspaceOperation::Act { .. } => return act(state, envelope).await,
    };
    let route = RoutedOrigin {
        caller_gateway: envelope.caller_gateway.clone(),
        routing_gateway: envelope
            .request
            .via
            .clone()
            .expect("verified routing gateway"),
        remote_start: awaited.clone(),
    };
    let (uri, method, body) = match envelope.request.operation {
        WorkspaceOperation::Read { request } => {
            let path = request.path().map_err(ApiError::bad_request)?;
            let query = request.query_pairs().map_err(ApiError::bad_request)?;
            let mut url = reqwest::Url::parse("http://localhost").expect("literal origin");
            url.set_path(&path);
            url.query_pairs_mut().extend_pairs(query);
            (
                format!(
                    "{}{}",
                    url.path(),
                    url.query().map(|q| format!("?{q}")).unwrap_or_default()
                ),
                "GET",
                Body::empty(),
            )
        }
        WorkspaceOperation::Spawn { mut body } => {
            if let Some(verdict) =
                crate::engine::thread_events::SpawnVerdict::from_header(&envelope.verdict)
            {
                super::owner_door::require_allowed_spawn(
                    &verdict,
                    super::workspace_calls::requests_coding_agent(&body),
                )?;
            }
            body.insert("new_thread".into(), true.into());
            body.insert("caller_workspace".into(), envelope.caller_workspace.into());
            body.insert("caller_thread_id".into(), envelope.caller_thread_id.into());
            body.insert("mode".into(), "agent".into());
            (
                "/api/v1/chat/stream".into(),
                "POST",
                Body::from(
                    serde_json::to_vec(&body).map_err(|e| ApiError::internal(e.to_string()))?,
                ),
            )
        }
        WorkspaceOperation::Act { .. } => unreachable!("an act returned above"),
    };
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    request.headers_mut().extend(headers);
    let app = Router::new()
        .nest(
            "/api/v1",
            Router::new()
                .merge((super::effective_thread_surface(&state).workspace_op_receive_routes)())
                .merge(super::intelligence_ladder::router()),
        )
        .with_state(state);
    let response = scope_routed_origin(route, app.oneshot(request))
        .await
        .expect("router service is infallible");
    if let Some(thread) = spawned_thread.filter(|_| response.status().is_success()) {
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body,1024*1024).await
            .map_err(|_|ApiError::internal("The spawn was accepted but its acknowledgment could not be read. Inspect the requested thread before retrying."))?;
        let mut ack:serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_|ApiError::internal("The spawn acknowledgment was invalid. Inspect the requested thread before retrying."))?;
        let fields = ack
            .as_object_mut()
            .ok_or_else(|| ApiError::internal("The spawn acknowledgment was not an object."))?;
        fields.insert("thread_id".into(), thread);
        use lucidos_gateway_stamp::workspace_operation::{
            ACK_SPAWN_WORKSPACE, HEADER_SPAWN_WORKSPACE,
        };
        if let Some(id) = parts
            .headers
            .get(HEADER_SPAWN_WORKSPACE)
            .and_then(|value| value.to_str().ok())
        {
            fields.insert(ACK_SPAWN_WORKSPACE.into(), id.into());
        }
        fields.insert(
            ACK_REMOTE_START.into(),
            match &awaited {
                Some(pairing) => format!(
                    "Waiting for the owner of this workspace's gateway. It asks before \
                     agents on \"{}\" start threads, so the thread's first turn runs after \
                     its owner allows it.",
                    pairing.pairing_label
                ),
                None => REMOTE_START_STARTED.into(),
            }
            .into(),
        );
        let bytes = serde_json::to_vec(&ack).map_err(|e| ApiError::internal(e.to_string()))?;
        let mut response = Response::from_parts(parts, Body::from(bytes));
        response.headers_mut().remove(header::CONTENT_LENGTH);
        Ok(response)
    } else {
        Ok(response)
    }
}

/// Run a verified act as the owning agent, through the handler its closed
/// action names. A mutation is recorded before the handler runs.
async fn act(state: AppState, envelope: OperationEnvelope) -> Result<Response, ApiError> {
    use crate::engine::event_bus::{BusEvent, SystemEvent};
    use crate::engine::thread_events::MessageOrigin;
    let WorkspaceOperation::Act { request } = &envelope.request.operation else {
        return Err(ApiError::internal("Only an act runs as the owning agent."));
    };
    let thread_id = uuid::Uuid::parse_str(&envelope.caller_thread_id)
        .map_err(|_| ApiError::bad_request("An act names its caller thread by UUID."))?;
    let actor = MessageOrigin::OwningAgent {
        workspace_id: envelope.caller_workspace.clone(),
        thread_id,
    };
    let route = request.resolve().map_err(ApiError::bad_request)?;
    let file = matches!(
        request,
        lucidos_gateway_stamp::workspace_operation::ActRequest::DataRead { .. }
    );
    if route.mutates() {
        let arguments_digest = envelope
            .request
            .operation
            .digest()
            .map_err(ApiError::bad_request)?;
        state
            .engine
            .event_bus
            .emit(BusEvent::System(SystemEvent::OwningAgentActed {
                action: request.name(),
                arguments_digest,
                actor: actor.clone(),
            }))
            .await
            .map_err(|e| {
                crate::log_legacy!("[OwningAgent] Could not record {}: {e}", request.name());
                ApiError::internal("Could not record the act, so Lucidos did not run it.")
            })?;
    }
    let mut url = reqwest::Url::parse("http://localhost").expect("literal origin");
    url.set_path(&route.path);
    if !route.query.is_empty() {
        url.query_pairs_mut().extend_pairs(&route.query);
    }
    let uri = format!(
        "{}{}",
        url.path(),
        url.query().map(|q| format!("?{q}")).unwrap_or_default()
    );
    let method = match route.method {
        ActMethod::Get => "GET",
        ActMethod::Post => "POST",
        ActMethod::Put => "PUT",
        ActMethod::Delete => "DELETE",
    };
    let (content_type, body) = match route.body {
        ActBody::Empty => ("application/json", Body::empty()),
        ActBody::Json(value) => (
            "application/json",
            Body::from(serde_json::to_vec(&value).map_err(|e| ApiError::internal(e.to_string()))?),
        ),
        ActBody::Bytes(bytes) => ("application/octet-stream", Body::from(bytes)),
    };
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, content_type)
        .body(body)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    // INVARIANT: Only `ActRequest::resolve` picks a path, so a merged
    // router serves no handler beyond the closed actions.
    let app = Router::new()
        .nest(
            "/api/v1",
            Router::new()
                .merge((super::effective_thread_surface(&state).workspace_op_act_routes)())
                .merge(super::snapshots::router())
                .merge(super::data_api::router())
                .merge(super::settings::router())
                .merge(super::permissions::router())
                .merge(super::intelligence_ladder::router())
                .merge(sql::router()),
        )
        .layer(axum::extract::DefaultBodyLimit::max(
            lucidos_gateway_stamp::workspace_operation::MAX_ACT_WRITE_BYTES + 1024,
        ))
        .with_state(state);
    let response = scope_owning_agent(actor, app.oneshot(request))
        .await
        .expect("router service is infallible");
    as_json_reply(response, file).await
}

/// The source engine relays only a JSON reply. A file read, an empty success
/// and a plain-text refusal each become one. A file comes back as base64 even
/// when it holds JSON, so a reader can tell it from a handler's reply.
async fn as_json_reply(response: Response, file: bool) -> Result<Response, ApiError> {
    use base64::Engine as _;
    let (mut parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 32 * 1024 * 1024)
        .await
        .map_err(|_| ApiError::internal("The act's reply exceeds 32 MiB."))?;
    let success = parts.status.is_success();
    let json = if !(file && success) && serde_json::from_slice::<serde_json::Value>(&bytes).is_ok()
    {
        return Ok(Response::from_parts(parts, Body::from(bytes)));
    } else if !success {
        serde_json::json!({ "error": String::from_utf8_lossy(&bytes) })
    } else if bytes.is_empty() && !file {
        serde_json::json!({ "ok": true })
    } else {
        serde_json::json!({
            "content_base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
            "content_type": parts
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
        })
    };
    if parts.status == StatusCode::NO_CONTENT {
        parts.status = StatusCode::OK;
    }
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    Ok(Response::from_parts(parts, Body::from(json.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_shared::routed_origin;
    use lucidos_gateway_stamp::workspace_operation::{
        RECEIVE_ACT_ROUTE, RECEIVE_ROUTE, RECEIVE_START_ROUTE,
    };

    mod guard_tests {
        use super::*;

        #[test]
        fn the_router_serves_each_receive_route_by_its_literal() {
            let scanned: Vec<_> = crate::api::route_scan::scan_api_routes()
                .into_iter()
                .filter(|hit| hit.file == "workspace_operations.rs")
                .map(|hit| hit.path)
                .collect();
            for route in [RECEIVE_ROUTE, RECEIVE_START_ROUTE, RECEIVE_ACT_ROUTE] {
                assert!(
                    scanned.iter().any(|path| path == route),
                    "{route}: {scanned:?}"
                );
            }
        }
    }

    #[test]
    fn each_operation_kind_is_received_only_on_its_own_route() {
        use lucidos_gateway_stamp::workspace_operation::{
            OperationEnvelope, ReadKind, ReadRequest,
        };
        use lucidos_gateway_stamp::{Claim, StampKey};
        let key = StampKey::read_handover("ab".repeat(32).as_bytes()).unwrap();
        let signed = |operation| {
            let envelope = OperationEnvelope {
                request: RoutingRequest {
                    via: Some("routing-gateway".into()),
                    to: Some("stamp-test-workspace".into()),
                    operation,
                },
                caller_gateway: "source-gateway".into(),
                caller_workspace: "source".into(),
                caller_thread_id: uuid::Uuid::new_v4().to_string(),
                verdict: String::new(),
                nonce: uuid::Uuid::new_v4().to_string(),
            };
            let digest = envelope.digest().unwrap();
            let stamp = key.sign_now(Claim::WorkspaceOperation(envelope.claim(&digest)));
            SignedOperation { envelope, stamp }
        };
        let read = signed(WorkspaceOperation::Read {
            request: ReadRequest {
                kind: ReadKind::ThreadMessages,
                thread_id: Some(uuid::Uuid::new_v4().to_string()),
                query: Default::default(),
            },
        });
        let spawn = signed(WorkspaceOperation::Spawn {
            body: serde_json::json!({"message": "Start a task"})
                .as_object()
                .unwrap()
                .clone(),
        });
        assert!(require_route(OperationKind::Read, &read).is_ok());
        assert!(require_route(OperationKind::Spawn, &spawn).is_ok());
        for (served, signed, route) in [
            (OperationKind::Read, &spawn, RECEIVE_START_ROUTE),
            (OperationKind::Spawn, &read, RECEIVE_ROUTE),
        ] {
            let refused = require_route(served, signed).unwrap_err().into_response();
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
            let body = futures::executor::block_on(axum::body::to_bytes(refused.into_body(), 1024))
                .unwrap();
            assert!(
                String::from_utf8_lossy(&body).contains(route),
                "the refusal names the right route"
            );
        }
    }

    #[tokio::test]
    async fn the_real_source_handler_refuses_unbound_tokens_and_denied_spawn_roots() {
        use crate::core::subprocess_origin::{
            init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
        };
        use crate::engine::thread_events::MessageOrigin;
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };
        if !in_engine_child("api::workspace_operations::tests::the_real_source_handler_refuses_unbound_tokens_and_denied_spawn_roots").await { return; }
        let (pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let state = crate::api::permission_requests::tests::permission_test_state(
            engine.clone(),
            workspace.path().into(),
        )
        .await;
        init_agent_origin_secret("source-operation-test-secret".into());
        let operation = || RoutingRequest {
            via: Some("routing-gateway".into()),
            to: Some("target@cloud".into()),
            operation: WorkspaceOperation::Spawn {
                body:
                    serde_json::json!({"message":"Start a task","thread_id":uuid::Uuid::new_v4()})
                        .as_object()
                        .unwrap()
                        .clone(),
            },
        };
        for token in [
            None,
            Some("forged".into()),
            mint_agent_origin_token(None, 0, None),
        ] {
            let mut headers = HeaderMap::new();
            if let Some(token) = token {
                headers.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
            }
            let response = outbound(State(state.clone()), headers, Json(operation()))
                .await
                .unwrap_err()
                .into_response();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        for origin in [
            MessageOrigin::System,
            MessageOrigin::Webhook {
                webhook_id: "fixture-hook".into(),
                name: "Fixture hook".into(),
            },
            MessageOrigin::EventHook {
                slug: "fixture-gate".into(),
            },
        ] {
            let thread = uuid::Uuid::new_v4();
            crate::api::permission_requests::tests::open_turn(&engine.event_bus, thread, origin)
                .await;
            let before: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM events WHERE event_type='MessageReceived'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            let mut headers = HeaderMap::new();
            headers.insert(
                HEADER_AGENT_ORIGIN_TOKEN,
                mint_agent_origin_token(Some(thread), 0, None)
                    .unwrap()
                    .parse()
                    .unwrap(),
            );
            let response = outbound(State(state.clone()), headers, Json(operation()))
                .await
                .unwrap_err()
                .into_response();
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "source refusal must precede signing or a network request"
            );
            let after: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM events WHERE event_type='MessageReceived'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                before, after,
                "a refused source spawn emits no target or source submission"
            );
        }
        drop(state);
        drop(engine);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_owning_agent_is_an_agent_and_never_the_owner() {
        use crate::api::actor::{owner_attestation, require_attested_owner, OwnerAttestation};
        use crate::engine::thread_events::MessageOrigin;
        let actor = MessageOrigin::OwningAgent {
            workspace_id: "creator".into(),
            thread_id: uuid::Uuid::new_v4(),
        };
        assert!(owning_agent().is_none());
        scope_owning_agent(actor.clone(), async {
            let mut forwarded = HeaderMap::new();
            forwarded.insert(
                crate::core::subprocess_origin::HEADER_AGENT_ORIGIN_TOKEN,
                "forged-token".parse().unwrap(),
            );
            assert_eq!(actor::user_actor(&forwarded, None), Some(actor.clone()));
            assert_eq!(
                owner_attestation(&HeaderMap::new()),
                OwnerAttestation::Agent
            );
            let refused = require_attested_owner(&HeaderMap::new(), "owner only")
                .unwrap_err()
                .into_response();
            assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        })
        .await;
        assert!(owning_agent().is_none(), "nothing outside an act claims it");
        let mut forwarded = HeaderMap::new();
        forwarded.insert(
            crate::core::subprocess_origin::HEADER_AGENT_ORIGIN_TOKEN,
            "forged-token".parse().unwrap(),
        );
        assert_eq!(
            actor::user_actor(&forwarded, None),
            None,
            "another engine's token identifies nobody here"
        );
    }

    #[test]
    fn routed_spawns_cannot_carry_device_identity_or_existing_thread_controls() {
        for field in [
            "device_id",
            "input_chain",
            "input_seq",
            "parent_thread_id",
            "wake_mode",
            "view_state",
        ] {
            let mut body = serde_json::json!({"message":"Start a task", "thread_id":"00000000-0000-4000-8000-000000000001"})
                .as_object()
                .unwrap()
                .clone();
            body.insert(field.into(), "claimed".into());
            assert!(validate_spawn_body(&body).is_err(), "{field}");
        }
        let body = serde_json::json!({"message":"Start a task", "thread_id":"00000000-0000-4000-8000-000000000001", "mode":"agent", "coding_agent":"codex", "use_coding_agent":true});
        assert!(validate_spawn_body(body.as_object().unwrap()).is_ok());
        let mut with_hook_args = body.as_object().unwrap().clone();
        with_hook_args.insert("hook_args".into(), serde_json::json!({"ticket": "TK-1"}));
        assert!(validate_spawn_body(&with_hook_args).is_ok());
        for thread in [serde_json::Value::Null, "invalid".into()] {
            let mut invalid = body.as_object().unwrap().clone();
            invalid.insert("thread_id".into(), thread);
            assert!(validate_spawn_body(&invalid).is_err());
        }
    }

    #[tokio::test]
    async fn routed_provenance_is_local_to_the_verified_request() {
        assert!(routed_origin().is_none());
        let route = RoutedOrigin {
            caller_gateway: "source-gateway".into(),
            routing_gateway: "routing-gateway".into(),
            remote_start: Some(Box::new(RemoteStartAsk {
                pairing_id: "pairing-1".into(),
                pairing_label: "Laptop".into(),
            })),
        };
        scope_routed_origin(route.clone(), async {
            assert_eq!(routed_origin(), Some(route.clone()));
            let headers = super::super::gateway_stamp::test_support::stamped_workspace_call_headers(
                "source",
                None,
                &crate::engine::thread_events::SpawnVerdict::Allowed,
            );
            let origin = actor::build_message_origin(
                &headers,
                ActorMode::Agent,
                None,
                None,
                None,
                None,
                Some(super::super::actor::CallerOrigin {
                    workspace: "source".into(),
                    thread_id: None,
                    event_id: None,
                    mode: ActorMode::Agent,
                }),
            );
            assert!(
                matches!(origin, Some(crate::engine::thread_events::MessageOrigin::Workspace {
                caller_gateway: Some(source), routing_gateway: Some(router), remote_start, ..
            }) if source == "source-gateway" && router == "routing-gateway"
                && remote_start == route.remote_start)
            );
        })
        .await;
        assert!(routed_origin().is_none());
    }
}

#[cfg(feature = "test-support")]
pub mod event_wait_cases {
    use super::*;
    use crate::api::permission_requests::test_fixtures::{
        agent_thread, ask_prepared, create, end_chat_turn, open_turn, owner_device,
        permission_test_state,
    };
    use crate::engine::thread_events::{MessageOrigin, SpawnVerdict};
    use crate::engine::types::SharedEngine;
    use lucidos_gateway_stamp::workspace_operation::{ActRequest, OperationEnvelope};
    use lucidos_gateway_stamp::{Claim, StampKey};
    use std::path::PathBuf;
    use uuid::Uuid;

    fn signed_act(key: &StampKey, request: ActRequest, caller: Uuid) -> SignedOperation {
        let envelope = OperationEnvelope {
            request: RoutingRequest {
                via: Some("routing-gateway".into()),
                to: Some("stamp-test-workspace".into()),
                operation: WorkspaceOperation::Act { request },
            },
            caller_gateway: "routing-gateway".into(),
            caller_workspace: "creator".into(),
            caller_thread_id: caller.to_string(),
            verdict: String::new(),
            nonce: Uuid::new_v4().to_string(),
        };
        let digest = envelope.digest().unwrap();
        let stamp = key.sign_now(Claim::WorkspaceOperation(envelope.claim(&digest)));
        SignedOperation { envelope, stamp }
    }

    pub async fn run_routed_spawns_reserve_the_new_thread_while_queued(
        engine: SharedEngine,
        pool: &sqlx::PgPool,
        workspace_path: PathBuf,
    ) {
        let state = permission_test_state(engine.clone(), workspace_path).await;
        let mut policy = engine.thread_queue.policy().await;
        policy.max_concurrent_total = 0;
        engine.thread_queue.set_policy(policy, None).await.unwrap();
        super::super::gateway_stamp::test_support::stamp_for("fixture-device");
        let key = StampKey::read_handover("ab".repeat(32).as_bytes()).unwrap();
        let allowed = |signed: &SignedOperation| {
            let mut headers = HeaderMap::new();
            headers.insert(
                HEADER_REMOTE_START,
                RemoteStart::allowed()
                    .header_value(&key, "stamp-test-workspace", &signed.envelope.nonce)
                    .parse()
                    .unwrap(),
            );
            headers
        };
        let thread = Uuid::new_v4();
        let caller = Uuid::new_v4();
        let signed_spawn = || {
            let envelope = OperationEnvelope {
                request: RoutingRequest {
                    via: Some("routing-gateway".into()),
                    to: Some("stamp-test-workspace".into()),
                    operation: WorkspaceOperation::Spawn {
                        body: serde_json::json!({
                            "message": "Start a queued task",
                            "thread_id": thread,
                            "mode": "agent",
                        })
                        .as_object()
                        .unwrap()
                        .clone(),
                    },
                },
                caller_gateway: "source-gateway".into(),
                caller_workspace: "source".into(),
                caller_thread_id: caller.to_string(),
                verdict: SpawnVerdict::Allowed.to_header(),
                nonce: Uuid::new_v4().to_string(),
            };
            let digest = envelope.digest().unwrap();
            let stamp = key.sign_now(Claim::WorkspaceOperation(envelope.claim(&digest)));
            SignedOperation { envelope, stamp }
        };
        let responses = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            futures::future::join_all((0..64).map(|_| {
                let signed = signed_spawn();
                receive_start(State(state.clone()), allowed(&signed), Json(signed))
            })),
        )
        .await
        .expect("duplicate spawns must leave pool capacity for submission");
        let mut statuses: Vec<_> = responses
            .into_iter()
            .map(|response| response.into_response().status())
            .collect();
        statuses.sort();
        assert_eq!(statuses[0], StatusCode::OK);
        assert!(statuses[1..]
            .iter()
            .all(|status| *status == StatusCode::FORBIDDEN));
        let signed = signed_spawn();
        let repeated = receive_start(State(state.clone()), allowed(&signed), Json(signed))
            .await
            .into_response();
        assert_eq!(repeated.status(), StatusCode::FORBIDDEN);
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'ThreadQueued' \
             AND payload->'data'->>'thread_id' = $1",
        )
        .bind(thread.to_string())
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(queued, 1, "a queued spawn reserves its new thread identity");
        let messages: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'MessageReceived'")
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(messages, 0, "blocked capacity must leave the spawn queued");
    }

    pub async fn run_a_spawn_posted_to_the_read_route_is_refused_without_spending_its_nonce(
        engine: SharedEngine,
        workspace_path: PathBuf,
    ) {
        let state = permission_test_state(engine.clone(), workspace_path).await;
        let mut policy = engine.thread_queue.policy().await;
        policy.max_concurrent_total = 0;
        engine.thread_queue.set_policy(policy, None).await.unwrap();
        super::super::gateway_stamp::test_support::stamp_for("fixture-device");
        let key = StampKey::read_handover("ab".repeat(32).as_bytes()).unwrap();
        let envelope = OperationEnvelope {
            request: RoutingRequest {
                via: Some("routing-gateway".into()),
                to: Some("stamp-test-workspace".into()),
                operation: WorkspaceOperation::Spawn {
                    body: serde_json::json!({
                        "message": "Start a task",
                        "thread_id": Uuid::new_v4(),
                        "mode": "agent",
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                },
            },
            caller_gateway: "source-gateway".into(),
            caller_workspace: "source".into(),
            caller_thread_id: Uuid::new_v4().to_string(),
            verdict: SpawnVerdict::Allowed.to_header(),
            nonce: Uuid::new_v4().to_string(),
        };
        let digest = envelope.digest().unwrap();
        let stamp = key.sign_now(Claim::WorkspaceOperation(envelope.claim(&digest)));
        let nonce = envelope.nonce.clone();
        let signed = SignedOperation { envelope, stamp };
        let allowed = || {
            let mut headers = HeaderMap::new();
            headers.insert(
                HEADER_REMOTE_START,
                RemoteStart::allowed()
                    .header_value(&key, "stamp-test-workspace", &nonce)
                    .parse()
                    .unwrap(),
            );
            headers
        };
        let wrong = receive_read(State(state.clone()), allowed(), Json(signed.clone()))
            .await
            .unwrap_err()
            .into_response();
        assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
        let right = receive_start(State(state.clone()), allowed(), Json(signed))
            .await
            .into_response();
        assert_eq!(
            right.status(),
            StatusCode::OK,
            "the misrouted post must not have spent the nonce"
        );
    }

    pub async fn run_an_owning_agent_follows_up_and_dismisses_but_never_approves_a_permission_card(
        engine: SharedEngine,
        pool: &sqlx::PgPool,
        workspace_path: PathBuf,
    ) {
        let state = permission_test_state(engine.clone(), workspace_path).await;
        super::super::gateway_stamp::test_support::stamp_for("fixture-device");
        let key = StampKey::read_handover("ab".repeat(32).as_bytes()).unwrap();
        let caller = Uuid::new_v4();
        let act = |request: ActRequest| {
            let state = state.clone();
            let signed = signed_act(&key, request, caller);
            async move {
                let response = receive_act(State(state), HeaderMap::new(), Json(signed))
                    .await
                    .into_response();
                let status = response.status();
                let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                (status, String::from_utf8_lossy(&body).into_owned())
            }
        };

        let thread = agent_thread(&engine.event_bus).await;
        let request_id =
            crate::api::permission_requests::prepare(&engine.event_bus, thread, create("film-a"))
                .await
                .unwrap();
        let card = ask_prepared(&engine.event_bus, thread, &request_id).await;
        let allow = card.options[0].id.clone();
        let (status, body) = act(ActRequest::CardAnswer {
            thread_id: thread.to_string(),
            tool_use_id: card.tool_use_id.clone(),
            option_id: Some(allow),
            text: None,
        })
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, body) = act(ActRequest::CardDismiss {
            thread_id: thread.to_string(),
            tool_use_id: card.tool_use_id.clone(),
        })
        .await;
        assert!(status.is_success(), "{status}: {body}");
        let answered: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload->'answer' FROM events WHERE event_type = 'UserQuestionAnswered' \
             AND thread_id = $1",
        )
        .bind(thread)
        .fetch_optional(pool)
        .await
        .unwrap();
        assert_eq!(answered.unwrap()["kind"], "Canceled");

        let target = Uuid::new_v4();
        open_turn(&engine.event_bus, target, owner_device()).await;
        end_chat_turn(&engine.event_bus, target).await;
        let (status, body) = act(ActRequest::ThreadFollowUp {
            thread_id: target.to_string(),
            message: "Wrap up and report.".into(),
            urgent: false,
        })
        .await;
        assert!(status.is_success(), "{status}: {body}");
        assert!(body.contains("owning-agent"), "{body}");
        let origin: serde_json::Value = sqlx::query_scalar(
            "SELECT payload->'origin' FROM events WHERE event_type = 'MessageReceived' \
             AND thread_id = $1 ORDER BY sequence DESC LIMIT 1",
        )
        .bind(target)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(
            serde_json::from_value::<MessageOrigin>(origin).unwrap(),
            MessageOrigin::OwningAgent {
                workspace_id: "creator".into(),
                thread_id: caller,
            }
        );
    }

    pub async fn run_only_a_gateway_signed_act_runs_and_it_runs_as_the_recorded_owning_agent(
        engine: SharedEngine,
        pool: &sqlx::PgPool,
        workspace_path: PathBuf,
    ) {
        let state = permission_test_state(engine.clone(), workspace_path).await;
        super::super::gateway_stamp::test_support::stamp_for("fixture-device");
        let key = StampKey::read_handover("ab".repeat(32).as_bytes()).unwrap();
        let target = Uuid::new_v4();
        let caller = Uuid::new_v4();
        open_turn(
            &engine.event_bus,
            target,
            MessageOrigin::Device {
                device_id: "fixture-device".into(),
            },
        )
        .await;
        let archive = || ActRequest::ThreadArchive {
            thread_id: target.to_string(),
        };
        let count = |sql: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(sql)
                    .bind(target)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        let acted = "SELECT count(*) FROM events WHERE event_type = 'OwningAgentActed' \
                     AND payload->'data'->'actor'->>'kind' = 'owning_agent' AND $1 IS NOT NULL";
        let archived = "SELECT count(*) FROM thread_summaries \
                        WHERE thread_id = $1 AND archive_state = 'archived'";

        let forged = signed_act(&StampKey::generate().unwrap(), archive(), caller);
        let refused = receive_act(State(state.clone()), HeaderMap::new(), Json(forged))
            .await
            .unwrap_err()
            .into_response();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        let misrouted = receive_read(
            State(state.clone()),
            HeaderMap::new(),
            Json(signed_act(&key, archive(), caller)),
        )
        .await
        .unwrap_err()
        .into_response();
        assert_eq!(misrouted.status(), StatusCode::BAD_REQUEST);
        assert_eq!(count(acted).await, 0, "a refused act records nothing");
        assert_eq!(count(archived).await, 0, "a refused act changes nothing");

        let cancel = ActRequest::ThreadCancel {
            thread_id: target.to_string(),
        };
        for request in [cancel, archive()] {
            let response = receive_act(
                State(state.clone()),
                HeaderMap::new(),
                Json(signed_act(&key, request, caller)),
            )
            .await
            .into_response();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            assert!(
                status.is_success(),
                "{status}: {}",
                String::from_utf8_lossy(&body)
            );
        }
        assert_eq!(count(acted).await, 2, "each act is recorded");
        assert_eq!(count(archived).await, 1, "the acts ran");
        let actor: serde_json::Value = sqlx::query_scalar(
            "SELECT payload->'data'->'actor' FROM events WHERE event_type = 'OwningAgentActed' LIMIT 1",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(actor["workspace_id"], "creator");
        assert_eq!(actor["thread_id"], caller.to_string());
    }

    pub async fn run_an_owning_agent_edits_data_settings_and_grants_but_never_a_human_only_key(
        engine: SharedEngine,
        pool: &sqlx::PgPool,
        workspace_path: PathBuf,
    ) {
        use crate::core::preference_catalog::{PrefAccess, PrefScope, PrefSideEffect};
        use base64::Engine as _;
        let state = permission_test_state(engine.clone(), workspace_path.clone()).await;
        super::super::gateway_stamp::test_support::stamp_for("fixture-device");
        let key = StampKey::read_handover("ab".repeat(32).as_bytes()).unwrap();
        let caller = Uuid::new_v4();
        let act = |request: ActRequest| {
            let state = state.clone();
            let signed = signed_act(&key, request, caller);
            async move {
                let response = receive_act(State(state), HeaderMap::new(), Json(signed))
                    .await
                    .into_response();
                let status = response.status();
                let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                let json: serde_json::Value = serde_json::from_slice(&body)
                    .unwrap_or_else(|_| panic!("{status}: {}", String::from_utf8_lossy(&body)));
                (status, json)
            }
        };
        let recorded = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM events WHERE event_type = 'OwningAgentActed'",
            )
            .fetch_one(pool)
            .await
            .unwrap()
        };

        let path = "artifacts/owning-agent/report.bin";
        let content = vec![0u8, 159, 146, 150, b'\n'];
        let (status, _) = act(ActRequest::DataWrite {
            path: path.into(),
            content_base64: base64::engine::general_purpose::STANDARD.encode(&content),
        })
        .await;
        assert!(status.is_success(), "{status}");
        let (status, read) = act(ActRequest::DataRead { path: path.into() }).await;
        assert!(status.is_success(), "{status}: {read}");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(read["content_base64"].as_str().unwrap())
                .unwrap(),
            content,
            "a raw file comes back whole, as JSON"
        );
        let (status, _) = act(ActRequest::DataDelete { path: path.into() }).await;
        assert!(status.is_success(), "{status}");
        assert!(!workspace_path.join("data").join(path).exists());

        for content in [br#"{"ok":false}"#.to_vec(), Vec::new()] {
            let path = "artifacts/owning-agent/settings.json";
            let (status, _) = act(ActRequest::DataWrite {
                path: path.into(),
                content_base64: base64::engine::general_purpose::STANDARD.encode(&content),
            })
            .await;
            assert!(status.is_success(), "{status}");
            let (_, read) = act(ActRequest::DataRead { path: path.into() }).await;
            assert_eq!(
                read["content_base64"].as_str().map(|encoded| {
                    base64::engine::general_purpose::STANDARD
                        .decode(encoded)
                        .unwrap()
                }),
                Some(content),
                "a JSON or empty file still comes back as file bytes: {read}"
            );
        }

        let (status, rows) = act(ActRequest::DbQuery {
            sql: "SELECT 1 AS one".into(),
        })
        .await;
        assert!(status.is_success(), "{status}: {rows}");
        assert_eq!(rows["rows"], serde_json::json!([{ "one": 1 }]));
        let executed = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM events WHERE event_type = 'OwningAgentSqlExecuted'",
            )
            .fetch_one(pool)
            .await
            .unwrap()
        };
        let before = recorded().await;
        let (status, body) = act(ActRequest::DbExec {
            sql: "DELETE FROM _sqlx_migrations".into(),
        })
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            executed().await,
            0,
            "a refused statement records no execution"
        );
        let (status, body) = act(ActRequest::DbExec {
            sql: "SELECT 1".into(),
        })
        .await;
        assert!(status.is_success(), "{status}: {body}");
        assert_eq!(executed().await, 1);
        assert_eq!(
            recorded().await,
            before + 2,
            "each exec records its act first"
        );

        let catalog = engine.agent_registry().merged_pref_specs();
        let ordinary = catalog
            .iter()
            .find(|spec| {
                spec.access == PrefAccess::Agent
                    && spec.scope == PrefScope::Global
                    && spec.side_effect == PrefSideEffect::None
                    && spec.default_value().is_some()
            })
            .expect("an ordinary agent-settable key");
        let (status, body) = act(ActRequest::PreferenceSet {
            key: ordinary.key.into(),
            value: ordinary.default_value().unwrap().into(),
        })
        .await;
        assert!(status.is_success(), "{status}: {body}");
        let human_only = catalog
            .iter()
            .find(|spec| matches!(spec.access, PrefAccess::Human { .. }))
            .expect("a human-only key");
        let stored = || async {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT max(value) FROM preferences WHERE key = $1",
            )
            .bind(human_only.key)
            .fetch_one(pool)
            .await
            .unwrap()
        };
        let (value_before, before) = (stored().await, recorded().await);
        let (status, body) = act(ActRequest::PreferenceSet {
            key: human_only.key.into(),
            value: "owning-agent-value".into(),
        })
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(
            stored().await,
            value_before,
            "a human-only key stays the owner's"
        );
        assert_eq!(
            recorded().await,
            before + 1,
            "a refused mutation is still recorded"
        );

        let (status, body) = act(ActRequest::StandingGrantsSet {
            contents: "Bash(python3:*)\n".into(),
        })
        .await;
        assert!(status.is_success(), "{status}: {body}");
        let (status, grants) = act(ActRequest::StandingGrantsGet).await;
        assert!(status.is_success(), "{status}");
        assert!(grants.to_string().contains("Bash(python3:*)"), "{grants}");

        let before = recorded().await;
        for read in [
            ActRequest::PreferencesGet,
            ActRequest::PermissionsList { all: true },
            ActRequest::ChangeList,
            ActRequest::DataList { pattern: None },
        ] {
            let name = read.name();
            let (status, body) = act(read).await;
            assert!(status.is_success(), "{name}: {status}: {body}");
        }
        assert_eq!(recorded().await, before, "a read records nothing");
    }
}

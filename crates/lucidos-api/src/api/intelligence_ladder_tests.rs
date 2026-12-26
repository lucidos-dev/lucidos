#[cfg(test)]
use axum::body::Body;
#[cfg(test)]
use axum::http::{Request, StatusCode};
#[cfg(test)]
use axum::response::Response;
use serde_json::{json, Value};
#[cfg(test)]
use tower::ServiceExt;

use super::*;
#[cfg(test)]
use crate::api::gateway_stamp::test_support::stamped_device_headers;
#[cfg(test)]
use crate::api::permission_requests::test_fixtures::agent_headers;
use crate::api::permission_requests::test_fixtures::{
    agent_thread, answer_and_tap, ask_prepared, permission_test_state,
};
use crate::engine::permission::menu::ALLOW_ONCE_LABEL;
#[cfg(test)]
use crate::engine::permission::menu::{ALLOW_FOR_THIS_THREAD_LABEL, ALWAYS_ALLOW_LABEL};
use crate::engine::permission::Resolution;
#[cfg(test)]
use crate::test_support::{boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db};

#[cfg(test)]
const SORT: &str = "/intelligence-ladder/sort";

#[cfg(test)]
async fn call(state: &AppState, uri: &str, headers: HeaderMap, body: Value) -> (StatusCode, Value) {
    let method = if body.is_null() { "GET" } else { "POST" };
    send(router(), state, method, uri, headers, body).await
}

#[cfg(test)]
async fn models(
    state: &AppState,
    method: &str,
    uri: &str,
    headers: HeaderMap,
    body: Value,
) -> (StatusCode, Value) {
    let router = crate::api::settings::router();
    send(router, state, method, uri, headers, body).await
}

#[cfg(test)]
async fn send(
    router: axum::Router<AppState>,
    state: &AppState,
    method: &str,
    uri: &str,
    headers: HeaderMap,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(if body.is_null() {
            String::new()
        } else {
            body.to_string()
        }))
        .unwrap();
    request.headers_mut().extend(headers);
    let response: Response = router
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[cfg(test)]
fn owner() -> HeaderMap {
    stamped_device_headers("owner-phone")
}

#[cfg(test)]
fn sort_body(reason: &str) -> Value {
    json!({ "surface": "claude-code", "reason": reason })
}

#[tokio::test]
async fn an_agent_edits_a_ladder_only_while_it_holds_the_owners_permission() {
    if !in_engine_child(
        "api::intelligence_ladder::tests::an_agent_edits_a_ladder_only_while_it_holds_the_owners_permission",
    )
    .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
    let bus = state.engine.event_bus.clone();
    let thread = agent_thread(&bus).await;
    let agent = || agent_headers(Some(thread));

    let (status, body) = call(&state, SORT, owner(), sort_body("")).await;
    assert_eq!(status, StatusCode::OK, "the owner edits freely: {body}");

    let (status, body) = call(&state, SORT, agent(), sort_body("")).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an agent gives a reason: {body}"
    );

    let asked = |body: &Value| {
        assert_eq!(body["reason"], "permission_required", "{body}");
        body["request_id"].as_str().unwrap().to_owned()
    };
    let allow = |request_id: String, label: &'static str| {
        let bus = bus.clone();
        async move {
            let card = ask_prepared(&bus, thread, &request_id).await;
            let labels: Vec<&str> = card.options.iter().map(|o| o.label.as_str()).collect();
            assert!(labels.contains(&ALLOW_FOR_THIS_THREAD_LABEL), "{labels:?}");
            assert!(!labels.contains(&ALWAYS_ALLOW_LABEL), "{labels:?}");
            let picked = card.pick(label);
            assert!(matches!(
                answer_and_tap(&bus, thread, &card, picked).await,
                Resolution::Granted(_)
            ));
        }
    };

    let (status, body) = call(&state, SORT, agent(), sort_body("The swap.")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    allow(asked(&body), ALLOW_ONCE_LABEL).await;
    let (status, body) = call(&state, SORT, agent(), sort_body("The swap.")).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(&state, SORT, agent(), sort_body("The swap.")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    allow(asked(&body), ALLOW_FOR_THIS_THREAD_LABEL).await;
    for _ in 0..2 {
        let (status, body) = call(&state, SORT, agent(), sort_body("")).await;
        assert_eq!(status, StatusCode::OK, "this thread holds it: {body}");
    }

    let other = agent_thread(&bus).await;
    let (status, body) = call(&state, SORT, agent_headers(Some(other)), sort_body("Why.")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_refused_edit_gives_the_once_permission_back() {
    if !in_engine_child(
        "api::intelligence_ladder::tests::a_refused_edit_gives_the_once_permission_back",
    )
    .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
    let bus = state.engine.event_bus.clone();
    let thread = agent_thread(&bus).await;
    let agent = || agent_headers(Some(thread));

    let (status, body) = call(&state, SORT, agent(), sort_body("The swap.")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let request_id = body["request_id"].as_str().unwrap().to_owned();
    let card = ask_prepared(&bus, thread, &request_id).await;
    let picked = card.pick(ALLOW_ONCE_LABEL);
    assert!(matches!(
        answer_and_tap(&bus, thread, &card, picked).await,
        Resolution::Granted(_)
    ));

    let ladder = intelligence_ladder::load_with_registry(
        &state.pool,
        state.engine.agent_registry(),
        &state.engine.model_routes(),
        LadderSurface::CodingAgent(crate::runtime::AgentId::new("claude-code").unwrap()),
    )
    .await;
    let pair = ladder.default_intelligence_rung.as_ref().unwrap();
    let toggle = json!({"surface":"claude-code","model":pair.model,"effort":pair.effort,"reason":"The swap."});
    let (status, body) = call(
        &state,
        "/intelligence-ladder/turn-off",
        agent(),
        toggle.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let default = ladder.default_intelligence_rung.clone().unwrap().model;
    let remove = json!({ "surface": "claude-code", "model": default, "reason": "The swap." });
    let (status, body) = call(&state, "/intelligence-ladder/remove-model", agent(), remove).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = call(&state, SORT, agent(), sort_body("The swap.")).await;
    assert_eq!(status, StatusCode::OK, "the grant came back: {body}");
    let (status, body) = call(&state, SORT, agent(), sort_body("The swap.")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "and is spent once: {body}");
    for verb in ["turn-on", "turn-off", "reset"] {
        let (status, body) = call(
            &state,
            &format!("/intelligence-ladder/{verb}"),
            agent(),
            toggle.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_owner_sets_the_rungs_and_removes_a_model() {
    if !in_engine_child(
        "api::intelligence_ladder::tests::the_owner_sets_the_rungs_and_removes_a_model",
    )
    .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let state = permission_test_state(engine, workspace.path().to_path_buf()).await;

    let (status, ladder) = call(
        &state,
        "/intelligence-ladder?surface=claude-code",
        HeaderMap::new(),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ladder}");
    let default_model = ladder["default_rung"]["model"].as_str().unwrap().to_owned();
    let on: Vec<Value> = ladder["rungs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["on"] == true)
        .map(|r| json!({ "model": r["model"], "effort": r["effort"] }))
        .collect();
    let dropped = on
        .iter()
        .position(|r| r["model"] != default_model.as_str())
        .expect("a rung runs another model than the default");
    let mut kept = on.clone();
    let gone = kept.remove(dropped);

    let toggle = json!({"surface":"claude-code","model":gone["model"],"effort":gone["effort"]});
    for (verb, expected) in [("turn-off", &kept), ("turn-on", &on), ("turn-off", &kept)] {
        let path = format!("/intelligence-ladder/{verb}");
        let (status, body) = call(&state, &path, owner(), toggle.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["rungs"], json!(expected));
        assert_eq!(
            call(&state, &path, owner(), toggle.clone()).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        call(
            &state,
            "/intelligence-ladder/reset",
            owner(),
            json!({"surface":"claude-code"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, reset) = call(
        &state,
        "/intelligence-ladder?surface=claude-code",
        owner(),
        Value::Null,
    )
    .await;
    assert_eq!(reset["customised"], false);
    assert_eq!(reset["default_rung"], ladder["default_rung"]);

    let second = kept
        .iter()
        .find(|pair| pair["model"] != default_model.as_str())
        .unwrap();
    let other = json!({"surface":"claude-code","model":second["model"],"effort":second["effort"]});
    let path = "/intelligence-ladder/turn-off";
    let (first, second_result) = tokio::join!(
        call(&state, path, owner(), toggle),
        call(&state, path, owner(), other)
    );
    assert_eq!(first.0, StatusCode::OK);
    assert_eq!(second_result.0, StatusCode::OK);
    let (_, after) = call(
        &state,
        "/intelligence-ladder?surface=claude-code",
        owner(),
        Value::Null,
    )
    .await;
    for removed in [&gone, second] {
        assert!(after["rungs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["model"] == removed["model"]
                && r["effort"] == removed["effort"]
                && r["on"] == false));
    }

    let set = json!({ "surface": "claude-code", "rungs": kept });
    let (status, body) = call(&state, "/intelligence-ladder/rungs", owner(), set).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rungs"], json!(kept));

    let remove = |model: &str| json!({ "surface": "claude-code", "model": model });
    let (status, body) = call(
        &state,
        "/intelligence-ladder/remove-model",
        owner(),
        remove(&default_model),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "never the default: {body}");

    let model = kept
        .iter()
        .find(|r| r["model"] != default_model.as_str())
        .map_or(gone["model"].clone(), |r| r["model"].clone());
    let model = model.as_str().unwrap();
    let (status, body) = call(
        &state,
        "/intelligence-ladder/remove-model",
        owner(),
        remove(model),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let left = body["rungs"].as_array().unwrap();
    assert!(left.iter().all(|r| r["model"] != model), "{body}");
    teardown_test_db(&db).await;
}

async fn chat_ladder(state: &AppState) -> intelligence_ladder::IntelligenceLadder {
    intelligence_ladder::load(
        &state.pool,
        &state.engine.model_routes(),
        LadderSurface::Chat,
    )
    .await
}

async fn removable_laddered_model(state: &AppState) -> String {
    let ladder = chat_ladder(state).await;
    let offer =
        intelligence_ladder::ChatOffer::load(&state.pool, state.engine.model_routes()).await;
    let default = intelligence_ladder::default_chat_selection(&state.pool, &offer)
        .await
        .model;
    ladder
        .pairs()
        .into_iter()
        .map(|r| r.model)
        .find(|m| *m != default)
        .expect("a model on the chat ladder besides the default's")
}

#[cfg(test)]
fn asked(body: &Value) -> String {
    assert_eq!(body["reason"], "permission_required", "{body}");
    body["request_id"].as_str().unwrap().to_owned()
}

async fn allow_once(
    bus: &crate::engine::event_bus::EventBus,
    thread: uuid::Uuid,
    request_id: &str,
) {
    let card = ask_prepared(bus, thread, request_id).await;
    let picked = card.pick(ALLOW_ONCE_LABEL);
    assert!(matches!(
        answer_and_tap(bus, thread, &card, picked).await,
        Resolution::Granted(_)
    ));
}

#[cfg(test)]
fn toggle(on: bool, reason: &str) -> Value {
    json!({ "on_chat_ladder": on, "reason": reason })
}

#[tokio::test]
async fn an_agent_toggles_a_model_on_the_chat_ladder_only_with_the_owners_permission() {
    if !in_engine_child(
        "api::intelligence_ladder::tests::an_agent_toggles_a_model_on_the_chat_ladder_only_with_the_owners_permission",
    )
    .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
    let bus = state.engine.event_bus.clone();
    let thread = agent_thread(&bus).await;
    let agent = || agent_headers(Some(thread));
    let model = removable_laddered_model(&state).await;
    let uri = format!("/models?id={model}");
    let listed = || async { chat_ladder(&state).await.lists_model(&model) };

    let (status, body) = models(&state, "PUT", &uri, agent(), toggle(false, "")).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an agent gives a reason: {body}"
    );

    let (status, body) = models(&state, "PUT", &uri, agent(), toggle(false, "The swap.")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let request_id = asked(&body);
    assert!(listed().await, "no permission changes nothing");

    allow_once(&bus, thread, &request_id).await;
    let (status, body) = models(&state, "PUT", &uri, agent(), toggle(false, "The swap.")).await;
    assert_eq!(
        (status, &body["success"]),
        (StatusCode::OK, &json!(true)),
        "{body}"
    );
    assert!(!listed().await, "the once grant paid for one edit");

    let (status, body) = models(&state, "PUT", &uri, agent(), toggle(true, "Back on.")).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the next edit asks again: {body}"
    );
    asked(&body);
    assert!(!listed().await);

    let (status, body) = models(&state, "PUT", &uri, owner(), toggle(true, "")).await;
    assert_eq!(
        (status, &body["success"]),
        (StatusCode::OK, &json!(true)),
        "{body}"
    );
    assert!(listed().await, "the owner edits freely");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_refused_model_edit_gives_the_once_permission_back() {
    if !in_engine_child(
        "api::intelligence_ladder::tests::a_refused_model_edit_gives_the_once_permission_back",
    )
    .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
    let bus = state.engine.event_bus.clone();
    let thread = agent_thread(&bus).await;
    let agent = || agent_headers(Some(thread));
    let unknown = "/models?id=no-such-model";
    let off_other = format!("/models?id={}", removable_laddered_model(&state).await);

    let (status, body) = models(&state, "PUT", unknown, agent(), toggle(false, "Why.")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    allow_once(&bus, thread, &asked(&body)).await;

    let (status, body) = models(&state, "PUT", unknown, agent(), toggle(false, "Why.")).await;
    assert_eq!(
        (status, &body["success"]),
        (StatusCode::OK, &json!(false)),
        "{body}"
    );

    let (status, body) = models(&state, "PUT", &off_other, agent(), toggle(false, "Why.")).await;
    assert_eq!(
        (status, &body["success"]),
        (StatusCode::OK, &json!(true)),
        "the grant came back: {body}"
    );
    let (status, body) = models(&state, "PUT", &off_other, agent(), toggle(true, "Why.")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "and is spent once: {body}");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn deleting_a_laddered_model_asks_the_owner_first() {
    if !in_engine_child(
        "api::intelligence_ladder::tests::deleting_a_laddered_model_asks_the_owner_first",
    )
    .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
    let bus = state.engine.event_bus.clone();
    let thread = agent_thread(&bus).await;
    let agent = || agent_headers(Some(thread));

    let other = removable_laddered_model(&state).await;
    let served = crate::core::ModelStore::get(&state.pool, &other)
        .await
        .unwrap()
        .unwrap();
    let id = "user-copy";
    let routes: Vec<Value> = served
        .routes
        .iter()
        .map(|r| json!({ "provider": r.provider, "id": r.wire_id(&served.id) }))
        .collect();
    let add = json!({ "id": id, "routes": routes });
    let (status, body) = models(&state, "POST", "/models", owner(), add).await;
    assert_eq!(
        (status, &body["success"]),
        (StatusCode::OK, &json!(true)),
        "{body}"
    );
    let registry = state.engine.model_routes().registry;
    for _ in 0..100 {
        if crate::llm::model_registry::routing_for(&registry, id).is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let on = format!("/models?id={id}");
    let (status, body) = models(&state, "PUT", &on, owner(), toggle(true, "")).await;
    assert_eq!(
        (status, &body["success"]),
        (StatusCode::OK, &json!(true)),
        "{body}"
    );
    assert!(chat_ladder(&state).await.lists_model(id));

    let delete = format!("/models?id={id}&reason=Retired.");
    let (status, body) = models(&state, "DELETE", &delete, agent(), Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let request_id = asked(&body);
    let kept = crate::core::ModelStore::get(&state.pool, id).await.unwrap();
    assert!(kept.is_some(), "no permission deletes nothing");

    allow_once(&bus, thread, &request_id).await;
    let (status, body) = models(&state, "DELETE", &delete, agent(), Value::Null).await;
    assert_eq!(
        (status, &body["success"]),
        (StatusCode::OK, &json!(true)),
        "{body}"
    );
    let gone = crate::core::ModelStore::get(&state.pool, id).await.unwrap();
    assert!(gone.is_none(), "the once grant paid for the delete");
    teardown_test_db(&db).await;
}

#[test]
fn unknown_or_misspelt_ladder_surface_is_refused() {
    let registry = lucidos_engine::test_support::test_coding_agent_registry();
    assert!(validate_surface(&registry, LadderSurface::Chat).is_ok());
    assert!(validate_surface(
        &registry,
        LadderSurface::from(CodingAgent::ClaudeCode.agent_id())
    )
    .is_ok());
    assert!(crate::runtime::AgentId::new("claude_code").is_err());
    for bad in ["claude-code-typo", "nonexistent"] {
        let surface = LadderSurface::CodingAgent(
            crate::runtime::AgentId::new(bad).expect("valid AgentId syntax"),
        );
        let err = validate_surface(&registry, surface).expect_err("unregistered surface must fail");
        assert_eq!(err.status, StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[test]
fn a_routed_ladder_card_names_its_workspace_and_pays_only_for_it() {
    let local = ladder_ask(None, "why").unwrap();
    assert_eq!(local.breadth, LADDER_BREADTH);
    assert!(local.question.contains("edit your intelligence ladders"));
    let routed = ladder_ask(Some("desk"), "why").unwrap();
    assert_eq!(routed.breadth, format!("{LADDER_BREADTH}:desk"));
    assert!(
        routed
            .question
            .contains("edit the intelligence ladders of workspace `desk`?"),
        "{}",
        routed.question
    );
    for bad in ["", "desk@cloud", "../desk", "a/b"] {
        assert!(ladder_ask(Some(bad), "why").is_err(), "{bad}");
    }
}

#[cfg(test)]
async fn routed_request_id(state: &AppState, caller: uuid::Uuid, workspace: &str) -> String {
    let RoutedLadderEdit::Asked(reply) =
        routed_ladder_edit_grant(state, caller, workspace, "The stage.")
            .await
            .unwrap()
    else {
        panic!("no grant for {workspace}, so the owner is asked");
    };
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX)
        .await
        .unwrap();
    asked(&serde_json::from_slice(&bytes).unwrap())
}

#[cfg(test)]
async fn routed_once(state: &AppState, caller: uuid::Uuid, workspace: &str) -> uuid::Uuid {
    match routed_ladder_edit_grant(state, caller, workspace, "The stage.")
        .await
        .unwrap()
    {
        RoutedLadderEdit::Forward(Some(once)) => once,
        RoutedLadderEdit::Forward(None) => panic!("an Allow once names its permission"),
        RoutedLadderEdit::Asked(_) => panic!("the grant for {workspace} pays"),
    }
}

#[tokio::test]
async fn a_routed_ladder_edit_spends_only_a_grant_for_its_own_workspace() {
    if !in_engine_child(
        "api::intelligence_ladder::tests::a_routed_ladder_edit_spends_only_a_grant_for_its_own_workspace",
    )
    .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
    let bus = state.engine.event_bus.clone();
    let thread = agent_thread(&bus).await;

    let (status, body) = call(
        &state,
        SORT,
        agent_headers(Some(thread)),
        sort_body("Mine."),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    allow_once(&bus, thread, &asked(&body)).await;
    let request_id = routed_request_id(&state, thread, "desk").await;
    let (status, body) = call(
        &state,
        SORT,
        agent_headers(Some(thread)),
        sort_body("Mine."),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the local grant stayed unspent: {body}"
    );

    allow_once(&bus, thread, &request_id).await;
    routed_request_id(&state, thread, "other").await;
    routed_once(&state, thread, "desk").await;
    routed_request_id(&state, thread, "desk").await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_refused_routed_ladder_edit_gives_the_once_permission_back() {
    if !in_engine_child(
        "api::intelligence_ladder::tests::a_refused_routed_ladder_edit_gives_the_once_permission_back",
    )
    .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
    let bus = state.engine.event_bus.clone();
    let thread = agent_thread(&bus).await;
    allow_once(
        &bus,
        thread,
        &routed_request_id(&state, thread, "desk").await,
    )
    .await;

    let refusals: [(StatusCode, &[u8]); 3] = [
        (StatusCode::BAD_REQUEST, br#"{"error":"not offered"}"#),
        (StatusCode::FORBIDDEN, br#"{"reason":"not_owning_agent"}"#),
        (StatusCode::OK, br#"{"success":false,"error":"no"}"#),
    ];
    for (status, body) in refusals {
        let once = routed_once(&state, thread, "desk").await;
        settle_routed_ladder_edit(&state, thread, Some(once), status, body)
            .await
            .unwrap();
    }
    let unsent = [
        ApiError::new(StatusCode::CONFLICT, "No signing key.").with_reason(OPERATION_NOT_SENT),
        ApiError::new(StatusCode::BAD_GATEWAY, "Unreachable.").with_reason(OPERATION_NOT_SENT),
    ];
    for error in unsent {
        let RoutedLadderEdit::Forward(Some(once)) =
            routed_ladder_edit_grant(&state, thread, "desk", "")
                .await
                .unwrap()
        else {
            panic!("a held grant pays without a fresh reason");
        };
        restore_unsent_routed_ladder_edit(&state, thread, Some(once), &error)
            .await
            .unwrap();
    }
    let once = routed_once(&state, thread, "desk").await;
    let uncertain = ApiError::new(StatusCode::CONFLICT, "Upgrade the gateway.");
    restore_unsent_routed_ladder_edit(&state, thread, Some(once), &uncertain)
        .await
        .unwrap();
    routed_request_id(&state, thread, "desk").await;
    allow_once(
        &bus,
        thread,
        &routed_request_id(&state, thread, "desk").await,
    )
    .await;
    let once = routed_once(&state, thread, "desk").await;
    settle_routed_ladder_edit(&state, thread, Some(once), StatusCode::BAD_GATEWAY, b"")
        .await
        .unwrap();
    routed_request_id(&state, thread, "desk").await;
    allow_once(
        &bus,
        thread,
        &routed_request_id(&state, thread, "desk").await,
    )
    .await;
    let once = routed_once(&state, thread, "desk").await;
    settle_routed_ladder_edit(
        &state,
        thread,
        Some(once),
        StatusCode::OK,
        br#"{"ok":true}"#,
    )
    .await
    .unwrap();
    routed_request_id(&state, thread, "desk").await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_owning_agent_act_passes_the_ladder_gate_and_is_recorded_as_itself() {
    if !in_engine_child(
        "api::intelligence_ladder::tests::an_owning_agent_act_passes_the_ladder_gate_and_is_recorded_as_itself",
    )
    .await
    {
        return;
    }
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
    let bus = state.engine.event_bus.clone();
    let thread = agent_thread(&bus).await;
    let actor = MessageOrigin::OwningAgent {
        workspace_id: "creator".into(),
        thread_id: uuid::Uuid::new_v4(),
    };

    let other = removable_laddered_model(&state).await;
    let rung = chat_ladder(&state)
        .await
        .pairs()
        .into_iter()
        .find(|r| r.model == other)
        .unwrap();
    let set_default = json!({
        "surface": "chat",
        "model": rung.model,
        "effort": rung.effort,
    });
    let changes = || async {
        sqlx::query_as::<_, (String, Option<Value>)>(
            "SELECT payload->'data'->>'key', payload->'data'->'actor' FROM events \
             WHERE event_type = 'PreferencesChanged' ORDER BY sequence",
        )
        .fetch_all(&state.pool)
        .await
        .unwrap()
    };
    let before = changes().await.len();
    let (status, body) = crate::api_shared::scope_owning_agent(
        actor.clone(),
        call(
            &state,
            "/intelligence-ladder/default",
            HeaderMap::new(),
            set_default,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let recorded = changes().await.split_off(before);
    assert!(!recorded.is_empty(), "the edit changed a preference");
    let expected = serde_json::to_value(&actor).unwrap();
    for (key, recorded_actor) in &recorded {
        assert_eq!(
            recorded_actor.as_ref(),
            Some(&expected),
            "{key}: {recorded:?}"
        );
    }

    let (status, body) = call(&state, SORT, agent_headers(Some(thread)), sort_body("Why.")).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a plain agent still asks: {body}"
    );
    asked(&body);
    teardown_test_db(&db).await;
}

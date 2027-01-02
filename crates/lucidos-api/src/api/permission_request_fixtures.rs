use super::*;
use crate::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
};
use crate::engine::event_bus::BusEvent;
#[cfg(feature = "test-support")]
use crate::engine::permission::menu::ALWAYS_ALLOW_LABEL;
use crate::engine::permission::prepare::{prepared_ask, PreparedAsk};
use crate::engine::permission::{
    resolve_answer, PermissionRequest, PermissionRow, PickedBy, Resolution,
};
use crate::engine::thread_events::{
    ActorMode, AnswerKind, EventChannel, EventMeta, MessageOrigin, QuestionOption, ThreadEvent,
};

/// INVARIANT: A session's private TMPDIR is a folder the guard never grants, so
/// a folder a test asks to grant lives in the working directory instead.
#[cfg(feature = "test-support")]
pub(crate) fn tempdir_outside_shared_temp() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("tempdir")
}

pub(crate) fn owner_device() -> MessageOrigin {
    MessageOrigin::Device {
        device_id: "owner-phone".into(),
    }
}

pub(crate) async fn open_turn(bus: &EventBus, thread_id: Uuid, origin: MessageOrigin) {
    let mode = match origin {
        MessageOrigin::Device { .. } => ActorMode::Human,
        _ => ActorMode::Agent,
    };
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: None,
            text: "work".into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: None,
            spawning_event_id: None,
            mode,
            model: None,
            reasoning_effort: None,
            origin: Some(origin),
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
}

pub async fn agent_thread(bus: &EventBus) -> Uuid {
    let thread = Uuid::new_v4();
    open_turn(
        bus,
        thread,
        MessageOrigin::ThreadLink {
            thread_id: Uuid::new_v4(),
            title: None,
            spawning_event_id: None,
            mode: ActorMode::Agent,
            direction: crate::engine::thread_events::ThreadDirection::Parent,
        },
    )
    .await;
    thread
}

pub struct AskedCard {
    pub tool_use_id: String,
    pub request: PermissionRequest,
    pub options: Vec<QuestionOption>,
}

impl AskedCard {
    pub fn pick(&self, label: &str) -> AnswerKind {
        let option_id = self
            .options
            .iter()
            .find(|o| o.label == label)
            .unwrap_or_else(|| panic!("the card offers {label}"))
            .id
            .clone();
        AnswerKind::Selected { option_id }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn labels(&self) -> Vec<&str> {
        self.options.iter().map(|o| o.label.as_str()).collect()
    }
}

pub async fn ask_prepared(bus: &EventBus, thread_id: Uuid, request_id: &str) -> AskedCard {
    let ask = serde_json::json!([{ "question": request_id }]);
    let tool = format!("toolu-{}", Uuid::new_v4());
    let PreparedAsk::Request { request, questions } =
        prepared_ask(bus.pool(), thread_id, &tool, &ask)
            .await
            .unwrap()
    else {
        panic!("the ask names a prepared request");
    };
    let request = *request;
    let parsed = crate::engine::question_parsing::parse_ask_user_question_inputs(
        &serde_json::json!({ "questions": questions }),
    )
    .unwrap()
    .remove(0);
    let tool_use_id = crate::engine::question_parsing::synth_question_id(&tool, 0);
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::UserQuestionAsked {
            tool_use_id: tool_use_id.clone(),
            batch: None,
            cc_session_id: String::new(),
            question: parsed.question,
            options: parsed.options.clone(),
            worktree_path: None,
            multi_select: false,
            owner_approval: None,
            permission_request: Some(request.clone()),
            prepared_card: None,
            hook_input: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
    AskedCard {
        tool_use_id,
        request,
        options: parsed.options,
    }
}

pub(crate) async fn tap(
    bus: &EventBus,
    thread_id: Uuid,
    card: &AskedCard,
    answer: AnswerKind,
    actor: Option<MessageOrigin>,
) -> Resolution {
    resolve_answer(
        bus,
        thread_id,
        &card.tool_use_id,
        &card.request,
        &answer,
        actor.as_ref(),
        PickedBy::Tap,
    )
    .await
    .unwrap()
}

pub async fn answer_and_tap(
    bus: &EventBus,
    thread_id: Uuid,
    card: &AskedCard,
    answer: AnswerKind,
) -> Resolution {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: card.tool_use_id.clone(),
            answer: answer.clone(),
            quiet: true,
        },
        meta: EventMeta::with_actor(Some(owner_device())),
    })
    .await
    .unwrap();
    tap(bus, thread_id, card, answer, Some(owner_device())).await
}

pub async fn grant(bus: &EventBus, thread_id: Uuid, ask: Ask, label: &str) {
    let request_id = prepare(bus, thread_id, ask).await.unwrap();
    let card = ask_prepared(bus, thread_id, &request_id).await;
    let picked = card.pick(label);
    assert!(matches!(
        answer_and_tap(bus, thread_id, &card, picked).await,
        Resolution::Granted(_)
    ));
}

pub(crate) fn create(slug: &str) -> Ask {
    workspace_ask(Action::CreateWorkspace, slug, "A film take needs it.").unwrap()
}

pub(super) async fn live_create(
    bus: &EventBus,
    thread_id: Uuid,
    slug: &str,
) -> Option<PermissionRow> {
    live_permission(
        bus.pool(),
        &thread_user(thread_id),
        Action::CreateWorkspace,
        Some(slug),
    )
    .await
    .unwrap()
}

#[cfg(feature = "test-support")]
pub async fn seed_snapshot_grant(bus: &EventBus) -> Uuid {
    let thread = agent_thread(bus).await;
    grant(bus, thread, create("tour-film-a"), ALWAYS_ALLOW_LABEL).await;
    thread
}

#[cfg(feature = "test-support")]
pub async fn assert_snapshot_grant_expired(bus: &EventBus, thread: Uuid) {
    assert!(live_create(bus, thread, "tour-film-a").await.is_none());
}

pub fn agent_headers(thread_id: Option<Uuid>) -> HeaderMap {
    init_agent_origin_secret("permission-request-test-secret".to_string());
    let mut h = HeaderMap::new();
    let token = mint_agent_origin_token(thread_id, 0, None)
        .expect("the secret is installed above, so minting cannot fail");
    h.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
    h
}

pub(crate) fn agent_post_request(
    uri: &str,
    headers: HeaderMap,
    body: &serde_json::Value,
) -> axum::http::Request<axum::body::Body> {
    let mut request = axum::http::Request::post(uri)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    request.headers_mut().extend(headers);
    request
}

#[cfg(feature = "test-support")]
pub(crate) async fn end_chat_turn(bus: &EventBus, thread_id: Uuid) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ResponseFailed {
            error: "turn over".into(),
            spend_cap: None,
            agent_exit: None,
            provider_error: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
}

pub(crate) async fn permission_test_state(
    engine: crate::engine::types::SharedEngine,
    workspace_path: std::path::PathBuf,
) -> crate::api::AppState {
    let pool = engine.pool().clone();
    let scheduler = crate::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
    crate::api::AppState {
        engine: engine.clone(),
        pool,
        event_store: engine.event_store().clone(),
        embedder: crate::memory::EmbedderSlot::empty(),
        memory_index: None,
        workspace_path,
        app_manager: engine.shared_app_manager(),
        scheduler,
        started_at: chrono::Utc::now(),
        pending_oauth_flows: Default::default(),
        reveal_tokens: Default::default(),
        socket_tickets: Default::default(),
        event_hooks: std::sync::Arc::new(crate::api::hooks::NoEventHooks),
        thread_api_surface: Default::default(),
    }
}

pub(crate) fn holds_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.windows(36).any(|w| {
        w.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
    })
}

pub(crate) fn split_reason(question: &str) -> (&str, &str) {
    let heading = format!("> **{}**\n", crate::engine::permission::REASON_HEADING);
    question
        .split_once(&heading)
        .expect("the reason sits under its own heading")
}

pub(crate) fn assert_quoted(quoted: &str) {
    for line in quoted.trim_end().split(['\n', '\r']) {
        assert!(line.starts_with('>'), "an unquoted reason line: {line:?}");
    }
}

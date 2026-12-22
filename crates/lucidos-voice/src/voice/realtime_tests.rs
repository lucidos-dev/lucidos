use super::*;
use crate::voice::provider::AudioFormat;

fn opening() -> SessionOpening {
    SessionOpening {
        instructions: "You are Lucidos.".to_string(),
        resident_block: "[WHAT YOU ALREADY KNOW]\nWorkspace: dev".to_string(),
        voice: "marin".to_string(),
        transcriber: "gpt-realtime-whisper".to_string(),
        audio: AudioFormat::default(),
        language: None,
        transcription_prompt: None,
    }
}

fn speaking(preference: &str) -> SessionOpening {
    SessionOpening {
        language: crate::voice::SpokenLanguage::resolve(preference),
        ..opening()
    }
}

fn transcribing(model: &str, preference: &str) -> SessionOpening {
    SessionOpening {
        transcriber: model.to_string(),
        language: crate::voice::SpokenLanguage::resolve(preference),
        ..opening()
    }
}

fn transcription_of(opening: &SessionOpening) -> serde_json::Value {
    session_update(opening)["session"]["audio"]["input"]["transcription"].clone()
}

#[test]
fn the_call_language_instruction_reaches_the_session() {
    for (preference, expected) in [
        ("", "keeps the language already in use"),
        ("Norwegian", "Speak Norwegian."),
        ("Klingon", "Speak Klingon."),
    ] {
        let mut config = opening();
        config.language = crate::voice::SpokenLanguage::resolve(preference);
        config.instructions = crate::voice::instructions_for(config.language.as_ref(), None, None);
        let frame = session_update(&config);
        assert!(frame["session"]["instructions"]
            .as_str()
            .unwrap()
            .contains(expected));
    }
}

#[test]
fn a_resolved_language_pins_the_transcriber() {
    assert_eq!(transcription_of(&speaking("Norwegian"))["language"], "no");
    assert_eq!(transcription_of(&speaking("Nynorsk"))["language"], "nn");
}

#[test]
fn the_configured_transcriber_is_the_one_asked_for() {
    let picked = SessionOpening {
        transcriber: "gpt-live-transcribe".to_string(),
        ..opening()
    };
    assert_eq!(transcription_of(&picked)["model"], "gpt-live-transcribe");
}

#[test]
fn an_unnamed_transcriber_falls_back_rather_than_going_mute() {
    for blank in ["", "   "] {
        let unnamed = SessionOpening {
            transcriber: blank.to_string(),
            ..opening()
        };
        assert_eq!(
            transcription_of(&unnamed)["model"],
            crate::core::prefs::MODEL_VOICE_TRANSCRIBER.default_text()
        );
    }
}

#[test]
fn only_unpinned_prompt_transcribers_receive_the_callers_words() {
    for model in [
        "gpt-transcribe",
        "gpt-live-transcribe",
        "gpt-realtime-whisper",
        "unknown",
    ] {
        for preference in ["", "Klingon", "Norwegian"] {
            let mut call = transcribing(model, preference);
            let mut expected = transcription_of(&call);
            call.transcription_prompt = Some("Hva skjer?".into());
            if matches!(model, "gpt-transcribe" | "gpt-live-transcribe")
                && preference != "Norwegian"
            {
                expected["prompt"] = json!("Hva skjer?");
            }
            assert_eq!(transcription_of(&call), expected, "{model} {preference}");
        }
    }
}

#[test]
fn an_unresolved_language_leaves_the_transcriber_alone() {
    let untouched = transcription_of(&opening());
    assert_eq!(untouched.get("language"), None);
    assert_eq!(transcription_of(&speaking("Klingon")), untouched);
}

#[test]
fn the_current_transcribers_take_their_language_as_an_array() {
    for model in ["gpt-live-transcribe", "gpt-transcribe"] {
        let config = transcription_of(&transcribing(model, "Norwegian"));
        assert_eq!(config["languages"], serde_json::json!(["no"]), "{}", model);
        assert_eq!(config.get("language"), None, "{} {}", model, config);
    }
    assert!(LANGUAGES_ARRAY_TRANSCRIBERS
        .contains(&crate::core::prefs::MODEL_VOICE_TRANSCRIBER.default_text()));
}

#[test]
fn every_other_transcriber_keeps_the_singular_language() {
    for model in ["gpt-realtime-whisper", "some-new-transcriber"] {
        let config = transcription_of(&transcribing(model, "Norwegian"));
        assert_eq!(config["language"], "no", "{}", model);
        assert_eq!(config.get("languages"), None, "{}", model);
    }
}

#[test]
fn an_unresolved_language_writes_neither_key_whichever_model_transcribes() {
    for model in ["gpt-transcribe", "gpt-realtime-whisper"] {
        for preference in ["", "Klingon"] {
            let config = transcription_of(&transcribing(model, preference));
            assert_eq!(config.get("language"), None, "{} {}", model, preference);
            assert_eq!(config.get("languages"), None, "{} {}", model, preference);
        }
    }
}

#[test]
fn the_talker_is_opened_with_its_three_tools_and_no_more() {
    let payload = session_update(&opening());
    let tools = payload["session"]["tools"]
        .as_array()
        .expect("a tool list")
        .clone();
    let named: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("a name"))
        .collect();
    assert_eq!(
        named,
        vec![
            crate::voice::DELEGATE_TOOL,
            crate::voice::ANSWER_TOOL,
            crate::voice::HANGUP_TOOL,
        ]
    );
    for tool in &tools {
        assert_eq!(tool["type"], "function");
    }
}

#[test]
fn the_asking_and_answering_tools_each_take_one_required_argument() {
    let payload = session_update(&opening());
    for (index, arg) in [
        (0, crate::voice::DELEGATE_REASON_ARG),
        (1, crate::voice::ANSWER_CHOICE_ARG),
    ] {
        let parameters = payload["session"]["tools"][index]["parameters"].clone();
        assert_eq!(parameters["required"], serde_json::json!([arg]));
        let properties = parameters["properties"].as_object().expect("properties");
        if index == 0 {
            assert_eq!(properties["retry_cut_request"]["type"], "boolean");
        } else {
            assert_eq!(properties.len(), 1);
        }
        assert!(
            properties.contains_key(arg),
            "the one property is not {:?}: {:?}",
            arg,
            properties
        );
        assert_eq!(properties[arg]["type"], "string");
    }
}

#[test]
fn the_hangup_tool_takes_nothing() {
    let parameters = session_update(&opening())["session"]["tools"][2]["parameters"].clone();
    assert_eq!(parameters["required"], serde_json::json!([]));
    assert!(parameters["properties"]
        .as_object()
        .expect("properties")
        .is_empty());
}

#[test]
fn the_talker_chooses_whether_to_call_anything() {
    assert_eq!(session_update(&opening())["session"]["tool_choice"], "auto");
}

#[test]
fn a_finished_tool_call_delegates_before_the_turn_ends() {
    let frame = serde_json::json!({
        "type": "response.function_call_arguments.done",
        "call_id": "call_abc",
        "name": "delegate",
        "arguments": "{\"reason\":\"they want this week's calendar\"}"
    });
    assert_eq!(
        map_event(&frame),
        vec![VoiceEvent::DelegationRequested {
            tool_call_id: "call_abc".to_string(),
            reason: "they want this week's calendar".to_string(),
            retry_cut_request: Some(false),
            finalized_timed_caller_turn: false,
        }]
    );
}

#[test]
fn only_an_explicit_retry_requests_earlier_words() {
    for retry in [json!(true), json!(false), json!("true"), Value::Null] {
        let frame = json!({
            "type": "response.function_call_arguments.done",
            "call_id": "call_retry",
            "name": "delegate",
            "arguments": json!({"reason":"schedule", "retry_cut_request":retry}).to_string()
        });
        assert!(matches!(map_event(&frame).as_slice(),
            [VoiceEvent::DelegationRequested { retry_cut_request, .. }] if *retry_cut_request == Some(retry == true)));
    }
}

#[test]
fn an_answer_carries_the_choice_the_talker_handed_back() {
    let frame = serde_json::json!({
        "type": "response.function_call_arguments.done",
        "call_id": "call_abc",
        "name": "answer",
        "arguments": "{\"choice\":\"command:req-1#allow-once\"}"
    });
    assert_eq!(
        map_event(&frame),
        vec![VoiceEvent::AnswerRequested {
            tool_call_id: "call_abc".to_string(),
            choice_id: "command:req-1#allow-once".to_string(),
        }]
    );
}

#[test]
fn a_hangup_carries_nothing_but_its_id() {
    let frame = serde_json::json!({
        "type": "response.function_call_arguments.done",
        "call_id": "call_abc",
        "name": "hang_up",
        "arguments": "{}"
    });
    assert_eq!(
        map_event(&frame),
        vec![VoiceEvent::HangupRequested {
            tool_call_id: "call_abc".to_string(),
        }]
    );
}

#[test]
fn a_delegation_with_no_reason_still_goes_through() {
    for arguments in ["{}", "{\"reason\":\"  \"}", "not json"] {
        let frame = serde_json::json!({
            "type": "response.function_call_arguments.done",
            "call_id": "call_abc",
            "name": "delegate",
            "arguments": arguments
        });
        match map_event(&frame).as_slice() {
            [VoiceEvent::DelegationRequested { reason, .. }] => {
                assert_eq!(reason, "the talker gave no reason", "{}", arguments)
            }
            other => panic!("{} produced {:?}", arguments, other),
        }
    }
}

#[test]
fn an_answer_with_no_choice_settles_nothing() {
    for arguments in ["{}", "{\"choice\":\"  \"}", "not json"] {
        let frame = serde_json::json!({
            "type": "response.function_call_arguments.done",
            "call_id": "call_abc",
            "name": "answer",
            "arguments": arguments
        });
        assert!(map_event(&frame).is_empty(), "{}", arguments);
    }
}

#[test]
fn a_call_to_a_tool_the_talker_does_not_hold_is_ignored() {
    let frame = serde_json::json!({
        "type": "response.function_call_arguments.done",
        "call_id": "call_abc",
        "name": "send_email",
        "arguments": "{\"reason\":\"x\"}"
    });
    assert!(map_event(&frame).is_empty());
}

#[test]
fn a_tool_call_with_no_id_is_dropped() {
    let frame = serde_json::json!({
        "type": "response.function_call_arguments.done",
        "name": "delegate",
        "arguments": "{\"reason\":\"x\"}"
    });
    assert!(map_event(&frame).is_empty());
}

#[test]
fn end_of_turn_is_decided_semantically() {
    let payload = session_update(&opening());
    assert_eq!(
        payload["session"]["audio"]["input"]["turn_detection"]["type"],
        "semantic_vad"
    );
}

#[test]
fn the_provider_never_cuts_its_own_reply() {
    let payload = session_update(&opening());
    assert_eq!(
        payload["session"]["audio"]["input"]["turn_detection"]["interrupt_response"],
        false
    );
}

#[test]
fn the_instructions_reach_the_opening_payload() {
    let payload = session_update(&opening());
    assert_eq!(payload["session"]["instructions"], "You are Lucidos.");
}

#[test]
fn the_resident_block_opens_the_history_rather_than_the_instructions() {
    let payload = session_update(&opening());
    let instructions = payload["session"]["instructions"].as_str().unwrap();
    assert!(!instructions.contains("WHAT YOU ALREADY KNOW"));

    let item = history_item(&opening().resident_block);
    assert_eq!(item["type"], "conversation.item.create");
    assert_eq!(
        item["item"]["content"][0]["text"],
        opening().resident_block.as_str()
    );
}

#[test]
fn a_finished_turn_reports_the_cached_and_fresh_split() {
    let done = serde_json::json!({
        "type": "response.done",
        "response": {
            "usage": {
                "input_tokens": 1200,
                "output_tokens": 64,
                "input_token_details": { "cached_tokens": 1024 }
            },
            "output": [{ "content": [{ "transcript": "I am checking." }] }]
        }
    });
    let events = map_event(&done);
    assert_eq!(events.len(), 1);
    match &events[0] {
        VoiceEvent::TalkerTurnEnded { transcript, usage } => {
            assert_eq!(transcript, "I am checking.");
            assert_eq!(usage.input_tokens, 1200);
            assert_eq!(usage.output_tokens, 64);
            assert_eq!(usage.cache_read_tokens, 1024);
            assert_eq!(usage.cache_creation_tokens, 0);
            assert_eq!(usage.modality, None);
        }
        other => panic!("expected a finished turn, got {:?}", other),
    }
}

#[test]
fn a_finished_turn_reports_the_modality_split() {
    let done = serde_json::json!({
        "type": "response.done",
        "response": {
            "usage": {
                "total_tokens": 1264,
                "input_tokens": 1200,
                "output_tokens": 64,
                "input_token_details": {
                    "text_tokens": 176,
                    "audio_tokens": 1024,
                    "image_tokens": 0,
                    "cached_tokens": 1024,
                    "cached_tokens_details": {
                        "text_tokens": 100,
                        "audio_tokens": 924,
                        "image_tokens": 0
                    }
                },
                "output_token_details": { "text_tokens": 20, "audio_tokens": 44 }
            },
            "output": [{ "content": [{ "transcript": "I am checking." }] }]
        }
    });
    let usage = done_usage(&done);
    assert_eq!(usage.input_tokens, 1200);
    assert_eq!(usage.output_tokens, 64);
    assert_eq!(usage.cache_read_tokens, 1024);
    assert_eq!(
        usage.modality,
        Some(ModalityUsage {
            input_text_tokens: 176,
            input_audio_tokens: 1024,
            input_image_tokens: 0,
            cache_read_text_tokens: 100,
            cache_read_audio_tokens: 924,
            cache_read_image_tokens: 0,
            output_text_tokens: 20,
            output_audio_tokens: 44,
        })
    );
}

#[test]
fn the_parts_add_up_to_the_totals() {
    let done = serde_json::json!({
        "type": "response.done",
        "response": { "usage": {
            "input_tokens": 1200,
            "output_tokens": 64,
            "input_token_details": {
                "text_tokens": 176, "audio_tokens": 1024, "image_tokens": 0,
                "cached_tokens": 1024,
                "cached_tokens_details": { "text_tokens": 100, "audio_tokens": 924, "image_tokens": 0 }
            },
            "output_token_details": { "text_tokens": 20, "audio_tokens": 44 }
        }}
    });
    let usage = done_usage(&done);
    let m = usage.modality.expect("a full frame reports a split");
    assert_eq!(
        m.input_text_tokens + m.input_audio_tokens + m.input_image_tokens,
        usage.input_tokens
    );
    assert_eq!(
        m.cache_read_text_tokens + m.cache_read_audio_tokens + m.cache_read_image_tokens,
        usage.cache_read_tokens
    );
    assert_eq!(
        m.output_text_tokens + m.output_audio_tokens,
        usage.output_tokens
    );
}

#[test]
fn a_frame_with_no_detail_reports_no_split() {
    let done = serde_json::json!({
        "type": "response.done",
        "response": { "usage": { "input_tokens": 900, "output_tokens": 40 } }
    });
    let usage = done_usage(&done);
    assert_eq!(usage.input_tokens, 900);
    assert_eq!(usage.output_tokens, 40);
    assert_eq!(usage.cache_read_tokens, 0);
    assert_eq!(usage.cache_creation_tokens, 0);
    assert_eq!(usage.modality, None);
}

#[test]
fn a_half_reported_split_is_no_split() {
    let done = serde_json::json!({
        "type": "response.done",
        "response": { "usage": {
            "input_tokens": 1200,
            "output_tokens": 64,
            "input_token_details": {
                "text_tokens": 176, "audio_tokens": 1024, "cached_tokens": 1024
            }
        }}
    });
    let usage = done_usage(&done);
    assert_eq!(usage.input_tokens, 1200);
    assert_eq!(usage.cache_read_tokens, 1024);
    assert_eq!(usage.modality, None);
}

#[test]
fn a_split_that_disagrees_is_stored_unrescaled() {
    let done = serde_json::json!({
        "type": "response.done",
        "response": { "usage": {
            "input_tokens": 1200,
            "output_tokens": 64,
            "input_token_details": {
                "text_tokens": 100, "audio_tokens": 200, "cached_tokens": 0
            },
            "output_token_details": { "text_tokens": 1, "audio_tokens": 2 }
        }}
    });
    let usage = done_usage(&done);
    assert_eq!(usage.input_tokens, 1200, "the flat total wins");
    assert_eq!(usage.output_tokens, 64, "the flat total wins");
    let m = usage.modality.expect("a reported split is kept");
    assert_eq!(m.input_text_tokens, 100);
    assert_eq!(m.input_audio_tokens, 200);
    assert_eq!(m.output_text_tokens, 1);
    assert_eq!(m.output_audio_tokens, 2);
}

#[test]
fn audio_arrives_decoded() {
    let encoded = base64::engine::general_purpose::STANDARD.encode([1u8, 2, 3, 4]);
    let frame = serde_json::json!({
        "type": "response.output_audio.delta",
        "delta": encoded
    });
    assert_eq!(map_event(&frame), vec![VoiceEvent::Audio(vec![1, 2, 3, 4])]);
}

#[test]
fn a_finished_user_utterance_becomes_one_turn() {
    let frame = serde_json::json!({
        "type": "conversation.item.input_audio_transcription.completed",
        "transcript": "what have I got running"
    });
    assert_eq!(
        map_event(&frame),
        vec![VoiceEvent::UserTurnEnded {
            transcript: "what have I got running".to_string()
        }]
    );
}

#[test]
fn a_caller_partial_becomes_one_transcript_event() {
    let frame = serde_json::json!({
        "type": "conversation.item.input_audio_transcription.delta",
        "delta": "what have I"
    });
    assert_eq!(
        map_event(&frame),
        vec![VoiceEvent::UserTranscript {
            text: "what have I".to_string()
        }]
    );
}

#[test]
fn a_partial_with_no_words_is_dropped() {
    let absent = serde_json::json!({
        "type": "conversation.item.input_audio_transcription.delta"
    });
    assert_eq!(map_event(&absent), vec![]);

    let empty = serde_json::json!({
        "type": "conversation.item.input_audio_transcription.delta",
        "delta": ""
    });
    assert_eq!(map_event(&empty), vec![]);
}

#[test]
fn an_error_frame_names_what_went_wrong() {
    let frame = serde_json::json!({
        "type": "error",
        "error": { "message": "invalid_session" }
    });
    assert_eq!(
        map_event(&frame),
        vec![VoiceEvent::Failed {
            message: "invalid_session".to_string()
        }]
    );
}

#[test]
fn a_cancel_that_found_no_reply_is_not_a_failure() {
    let frame = serde_json::json!({
        "type": "error",
        "event_id": "event_1",
        "error": {
            "type": "invalid_request_error",
            "code": "response_cancel_not_active",
            "message": "Cancellation failed: no active response found",
            "param": null,
            "event_id": null
        }
    });
    assert_eq!(map_event(&frame), vec![]);
}

#[test]
fn another_invalid_request_error_still_ends_the_call() {
    let frame = serde_json::json!({
        "type": "error",
        "error": {
            "type": "invalid_request_error",
            "code": "invalid_value",
            "message": "Invalid value: 'pcm17'"
        }
    });
    assert_eq!(
        map_event(&frame),
        vec![VoiceEvent::Failed {
            message: "Invalid value: 'pcm17'".to_string()
        }]
    );
}

#[test]
fn the_caller_starting_to_speak_is_its_own_event_and_not_an_interruption() {
    let frame = serde_json::json!({ "type": "input_audio_buffer.speech_started" });
    assert_eq!(map_event(&frame), vec![VoiceEvent::CallerStartedSpeaking]);
    assert!(!map_event(&frame).contains(&VoiceEvent::Interrupted));
}

#[test]
fn a_cancelled_response_reports_the_interruption_and_still_bills_it() {
    let frame = serde_json::json!({
        "type": "response.done",
        "response": {
            "status": "cancelled",
            "usage": { "input_tokens": 300, "output_tokens": 8 }
        }
    });
    let events = map_event(&frame);
    assert_eq!(events.len(), 2, "{:?}", events);
    assert_eq!(events[0], VoiceEvent::Interrupted);
    match &events[1] {
        VoiceEvent::TalkerTurnEnded { usage, .. } => assert_eq!(usage.output_tokens, 8),
        other => panic!("expected the turn to still be reported, got {:?}", other),
    }
}

#[test]
fn a_failed_response_is_a_failure_rather_than_a_turn() {
    let frame = serde_json::json!({
        "type": "response.done",
        "response": {
            "status": "failed",
            "status_details": { "error": { "message": "server_error" } }
        }
    });
    assert_eq!(
        map_event(&frame),
        vec![VoiceEvent::Failed {
            message: "server_error".to_string()
        }]
    );
}

#[test]
fn a_response_with_no_status_is_an_ordinary_turn() {
    let frame = serde_json::json!({ "type": "response.done", "response": {} });
    assert!(matches!(
        map_event(&frame).as_slice(),
        [VoiceEvent::TalkerTurnEnded { .. }]
    ));
}

#[test]
fn a_frame_the_seam_has_no_word_for_maps_to_nothing() {
    for kind in [
        "session.created",
        "session.updated",
        "response.created",
        "rate_limits.updated",
    ] {
        let frame = serde_json::json!({ "type": kind });
        assert!(map_event(&frame).is_empty(), "{} produced an event", kind);
    }
}

#[tokio::test]
#[ignore]
async fn a_real_session_accepts_the_opening_payload() {
    crate::net_config::install_crypto_provider();
    let Ok(api_key) = std::env::var("OPENAI_API_KEY") else {
        crate::log_legacy!("skipped: OPENAI_API_KEY is not set");
        return;
    };
    let model = std::env::var("LUCIDOS_VOICE_TALKER_MODEL")
        .unwrap_or_else(|_| "gpt-realtime-2.1".to_string());
    crate::log_legacy!("opening a session on {}", model);

    let pinned = SessionOpening {
        transcriber: crate::core::prefs::MODEL_VOICE_TRANSCRIBER
            .default_text()
            .to_string(),
        ..speaking("Norwegian")
    };
    let provider = RealtimeProvider::new(api_key, model);
    let mut session = provider.open(pinned).await.expect("connect");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, session.next()).await {
            Ok(Some(VoiceEvent::Failed { message })) => {
                panic!("the opening payload was refused: {}", message)
            }
            Ok(Some(other)) => crate::log_legacy!("received {:?}", other),
            Ok(None) => panic!("the provider closed the socket"),
            Err(_) => break,
        }
    }
    session.close().await;
}

#[test]
fn an_unnamed_call_is_recovered_from_the_argument_it_carries() {
    let delegating = serde_json::json!({
        "type": "response.function_call_arguments.done",
        "call_id": "call_abc",
        "arguments": "{\"reason\":\"they want this week's calendar\"}"
    });
    assert_eq!(
        map_event(&delegating),
        vec![VoiceEvent::DelegationRequested {
            tool_call_id: "call_abc".to_string(),
            reason: "they want this week's calendar".to_string(),
            retry_cut_request: Some(false),
            finalized_timed_caller_turn: false,
        }]
    );

    let answering = serde_json::json!({
        "type": "response.function_call_arguments.done",
        "call_id": "call_abc",
        "arguments": "{\"choice\":\"command:req-1#deny\"}"
    });
    assert_eq!(
        map_event(&answering),
        vec![VoiceEvent::AnswerRequested {
            tool_call_id: "call_abc".to_string(),
            choice_id: "command:req-1#deny".to_string(),
        }]
    );
}

#[test]
fn an_unnamed_call_with_nothing_readable_is_dropped_rather_than_read_as_a_hangup() {
    for arguments in ["{}", "not json", "{\"something\":\"else\"}"] {
        let frame = serde_json::json!({
            "type": "response.function_call_arguments.done",
            "call_id": "call_abc",
            "arguments": arguments
        });
        assert!(map_event(&frame).is_empty(), "{}", arguments);
    }
}

async fn connected() -> (RealtimeSession, Socket) {
    use tokio_tungstenite::{tungstenite::protocol::Role, MaybeTlsStream, WebSocketStream};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, _) = listener.accept().await.unwrap();
    let client =
        WebSocketStream::from_raw_socket(MaybeTlsStream::Plain(client), Role::Client, None).await;
    let server =
        WebSocketStream::from_raw_socket(MaybeTlsStream::Plain(server), Role::Server, None).await;
    let (writer, reader) = client.split();
    (
        RealtimeSession::start(writer, reader, transcriber(&opening()).into()),
        server,
    )
}

async fn written(server: &mut Socket) -> Value {
    let frame = tokio::time::timeout(std::time::Duration::from_secs(2), server.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

async fn written_note(server: &mut Socket, text: &str) -> String {
    let mut frame = written(server).await;
    let id = frame["item"].as_object_mut().unwrap().remove("id").unwrap();
    assert_eq!(frame, history_item(text));
    id.as_str().unwrap().into()
}

#[tokio::test]
async fn reserve_before_create_and_keep_the_second_context_with_its_reply() {
    let (mut client, mut server) = connected().await;
    client.speak("one").await.unwrap();
    client.speak("two").await.unwrap();
    client.push_audio(&[1, 2]).await.unwrap();
    let note = written_note(&mut server, "one").await;
    let create = written(&mut server).await;
    assert_eq!(create["type"], "response.create");
    assert_eq!(
        create["response"]["input"],
        json!([{"type":"item_reference","id":note}])
    );
    assert_eq!(
        written(&mut server).await["type"],
        "input_audio_buffer.append"
    );
    for frame in [
        json!({"type":"response.created","response":{"id":"a","metadata":create["response"]["metadata"]}}),
        json!({"type":"response.done","response":{"id":"a","status":"completed"}}),
    ] {
        server.send(Message::Text(frame.to_string())).await.unwrap();
    }
    assert!(matches!(
        client.next().await,
        Some(VoiceEvent::TalkerTurnEnded { .. })
    ));
    written_note(&mut server, "two").await;
    assert_eq!(written(&mut server).await["type"], "response.create");
}

fn created(id: &str) -> Value {
    json!({"type":"response.created","response":{"id":id}})
}

fn completed(id: &str) -> Value {
    json!({"type":"response.done","response":{"id":id,"status":"completed"}})
}

fn conflict(request: &Value) -> Value {
    json!({"type":"error","error":{"code":"conversation_already_has_active_response","event_id":request["event_id"]}})
}

#[tokio::test]
async fn conflict_waits_for_matching_completion_and_retries_only_the_create_once() {
    let (mut client, mut server) = connected().await;
    client.speak("answer").await.unwrap();
    written_note(&mut server, "answer").await;
    let first = written(&mut server).await;
    client.receive(&created("other")).unwrap();
    client.receive(&conflict(&first)).unwrap();
    client.receive(&completed("stale")).unwrap();
    assert!(client.events.is_empty());
    client.push_audio(&[1, 2]).await.unwrap();
    assert_eq!(
        written(&mut server).await["type"],
        "input_audio_buffer.append"
    );
    client.receive(&completed("other")).unwrap();
    assert!(matches!(
        client.next().await,
        Some(VoiceEvent::TalkerTurnEnded { .. })
    ));
    let retry = written(&mut server).await;
    assert_eq!(retry["type"], "response.create");
    assert_ne!(retry["event_id"], first["event_id"]);
    client.receive(&created("third")).unwrap();
    client.receive(&conflict(&retry)).unwrap();
    assert!(matches!(
        client.next().await,
        Some(VoiceEvent::Failed { .. })
    ));
}

#[tokio::test]
async fn a_stale_error_cannot_authorize_another_create() {
    let (mut client, _server) = connected().await;
    client.speak("answer").await.unwrap();
    client.receive(&created("other")).unwrap();
    client
        .receive(&conflict(&json!({"event_id":"stale"})))
        .unwrap();
    assert!(matches!(
        client.next().await,
        Some(VoiceEvent::Failed { .. })
    ));
}

#[tokio::test]
async fn a_cut_before_acknowledgement_targets_only_its_response() {
    let (mut client, mut server) = connected().await;
    client.speak("answer").await.unwrap();
    client.cancel(1).await.unwrap();
    written_note(&mut server, "answer").await;
    let request = written(&mut server).await;
    let mut ack = created("current");
    ack["response"]["metadata"] = request["response"]["metadata"].clone();
    client.receive(&ack).unwrap();
    assert_eq!(
        written(&mut server).await,
        json!({"type":"response.cancel","response_id":"current"})
    );
    client.speak("after").await.unwrap();
    client.receive(&completed("current")).unwrap();
    written_note(&mut server, "after").await;
    assert_eq!(written(&mut server).await["type"], "response.create");
}

#[tokio::test(start_paused = true)]
async fn missing_completion_fails_without_an_unverified_retry() {
    let (mut client, _server) = connected().await;
    client.receive(&created("other")).unwrap();
    client.speak("answer").await.unwrap();
    tokio::time::advance(REPLY_TIMEOUT).await;
    assert!(matches!(
        client.next().await,
        Some(VoiceEvent::Failed { .. })
    ));
}

#[tokio::test]
async fn a_closed_socket_cannot_strand_a_request() {
    let (mut client, server) = connected().await;
    client.speak("answer").await.unwrap();
    drop(server);
    assert!(tokio::time::timeout(Duration::from_secs(2), client.next())
        .await
        .unwrap()
        .is_none());
}

#[test]
fn manual_turns_for_every_transcriber() {
    for model in LANGUAGES_ARRAY_TRANSCRIBERS
        .iter()
        .copied()
        .chain(["gpt-realtime-whisper"])
    {
        assert_eq!(
            session_update(&transcribing(model, ""))["session"]["audio"]["input"]["turn_detection"]
                ["create_response"],
            false
        );
    }
}

#[tokio::test]
async fn the_caller_final_precedes_the_wire_reply_request() {
    let (mut client, mut server) = connected().await;
    client
        .receive(&json!({"type":"input_audio_buffer.committed","item_id":"i"}))
        .unwrap();
    client.receive(&json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"i","transcript":"Allow once"})).unwrap();
    assert!(matches!(
        client.next().await,
        Some(VoiceEvent::InputCommitted)
    ));
    assert!(matches!(
        client.next().await,
        Some(VoiceEvent::Usage { .. })
    ));
    assert!(matches!(
        client.next().await,
        Some(VoiceEvent::UserTurnEnded { transcript }) if transcript == "Allow once"
    ));
    assert!(client.pending.is_none());
    client
        .receive(&json!({"type":"input_audio_buffer.committed","item_id":"later"}))
        .unwrap();
    client.receive(&json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"later","transcript":"What time is it?"})).unwrap();
    client.finish_caller_reply(false).unwrap();
    client.speak("Please repeat the option.").await.unwrap();
    let note = written_note(&mut server, "Please repeat the option.").await;
    let request = written(&mut server).await;
    assert_eq!(request["type"], "response.create");
    assert_eq!(
        request["response"]["input"],
        json!([{"type":"item_reference","id":note}])
    );
}

#[tokio::test]
async fn manual_turns_follow_commits_and_skip_noise() {
    let (mut client, mut server) = connected().await;
    for id in ["a", "b", "c", "d"] {
        client
            .receive(&json!({"type":"input_audio_buffer.committed","item_id":id}))
            .unwrap();
    }
    for (id, text) in [
        ("d", "<|x|>second"),
        ("c", " "),
        ("b", "<|stream Answering a user question"),
        ("a", "first"),
    ] {
        client.receive(&json!({"type":"conversation.item.input_audio_transcription.completed","item_id":id,"transcript":text})).unwrap();
    }
    client.finish_caller_reply(true).unwrap();
    let create = written(&mut server).await;
    assert_eq!(create["type"], "response.create");
    assert!(!client
        .events
        .iter()
        .any(|e| matches!(e, VoiceEvent::UserTurnEnded{transcript} if transcript=="second")));
    assert_eq!(
        create["response"]["input"],
        json!([{"type":"item_reference","id":"a"}])
    );
    client.receive(&json!({"type":"response.created","response":{"id":"a","metadata":create["response"]["metadata"]}})).unwrap();
    client.receive(&completed("a")).unwrap();
    assert!(
        matches!(client.events.back(),Some(VoiceEvent::UserTurnEnded{transcript}) if transcript=="second")
    );
    let finals: Vec<_> = client
        .events
        .iter()
        .filter_map(|event| match event {
            VoiceEvent::UserTurnEnded { transcript } if !transcript.is_empty() => {
                Some(transcript.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(finals, ["first", "second"]);
    client.finish_caller_reply(true).unwrap();
    let second = written(&mut server).await;
    assert_eq!(second["type"], "response.create");
    assert_eq!(
        second["response"]["input"],
        json!([{"type":"item_reference","id":"a"}, {"type":"item_reference","id":"d"}])
    );
    assert!(client.waiting.is_empty());
}

#[tokio::test]
async fn manual_turns_report_failed_transcription_without_creating() {
    let (mut client, _server) = connected().await;
    for kind in [
        "input_audio_buffer.committed",
        "conversation.item.input_audio_transcription.failed",
    ] {
        client.receive(&json!({"type":kind,"item_id":"a"})).unwrap();
    }
    assert!(client.pending.is_none());
    assert!(!client.events.is_empty());
}

#[tokio::test]
async fn caption_offsets_exclude_reply_leading_silence_but_keep_internal_pauses() {
    let (mut client, _server) = connected().await;
    let samples = (AudioFormat::default().sample_rate_hz / 10) as usize;
    let audio = |reply: &str, value: i16| {
        let delta =
            base64::engine::general_purpose::STANDARD.encode(value.to_le_bytes().repeat(samples));
        json!({"type":"response.output_audio.delta","response_id":reply,"item_id":"speech","delta":delta})
    };
    let caption = |reply: &str, text: &str| json!({"type":"response.output_audio_transcript.delta","response_id":reply,"delta":text});
    for (reply, words) in [("one", ["One", " two"]), ("next", ["Next", " reply"])] {
        for frame in [
            created(reply),
            audio(reply, 0),
            audio(reply, 0),
            audio(reply, 16_000),
            caption(reply, words[0]),
            audio(reply, 0),
            caption(reply, words[1]),
            completed(reply),
        ] {
            client.receive(&frame).unwrap();
        }
    }
    let offsets: Vec<_> = client
        .events
        .iter()
        .filter_map(|event| match event {
            VoiceEvent::TalkerTranscript { at_ms, .. } => Some(*at_ms),
            _ => None,
        })
        .collect();
    assert_eq!(offsets, [Some(0), Some(200), Some(0), Some(200)]);
}

#[tokio::test]
async fn manual_turns_truncate_a_finished_tail_without_cancelling_the_next() {
    let (mut client, mut server) = connected().await;
    client.receive(&created("one")).unwrap();
    let pcm = vec![0; (AudioFormat::default().sample_rate_hz * 2) as usize];
    let delta = base64::engine::general_purpose::STANDARD.encode(pcm);
    for item in ["first", "second", "third"] {
        client.receive(&json!({"type":"response.output_audio.delta","response_id":"one","item_id":item,"content_index":0,"delta":delta})).unwrap();
    }
    client.receive(&completed("one")).unwrap();
    client.receive(&created("two")).unwrap();
    client.cancel(1).await.unwrap();
    client.playback_stopped(1, 1270).await.unwrap();
    for (item, played) in [("second", 270), ("third", 0)] {
        let frame = written(&mut server).await;
        assert_eq!(frame["type"], "conversation.item.truncate");
        assert_eq!(frame["item_id"], item);
        assert_eq!(frame["audio_end_ms"], played);
        client.receive(&json!({"type":"error","error":{"code":"invalid_value","event_id":frame["event_id"]}})).unwrap();
    }
    assert_eq!(client.active.as_deref(), Some("two"));
    assert!(!client
        .events
        .iter()
        .any(|e| matches!(e, VoiceEvent::Failed { .. })));
}

#[tokio::test]
async fn playback_stop_reconciles_audio_received_before_cancel_completes() {
    let (mut client, mut server) = connected().await;
    client.receive(&created("one")).unwrap();
    let pcm = vec![0; (AudioFormat::default().sample_rate_hz * 2) as usize];
    let delta = base64::engine::general_purpose::STANDARD.encode(pcm);
    client.receive(&json!({"type":"response.output_audio.delta","response_id":"one","item_id":"first","content_index":0,"delta":delta})).unwrap();
    client.playback_stopped(1, 1000).await.unwrap();
    client.cancel(1).await.unwrap();
    assert_eq!(written(&mut server).await["type"], "response.cancel");
    client.receive(&json!({"type":"response.output_audio.delta","response_id":"one","item_id":"late","content_index":0,"delta":delta})).unwrap();
    client.receive(&completed("one")).unwrap();

    let frame = tokio::time::timeout(Duration::from_secs(1), written(&mut server))
        .await
        .unwrap();
    assert_eq!(frame["type"], "conversation.item.truncate");
    assert_eq!(frame["item_id"], "late");
    assert_eq!(frame["audio_end_ms"], 0);
}

#[tokio::test(start_paused = true)]
async fn manual_turns_abandon_missing_transcripts_once() {
    let (mut client, _server) = connected().await;
    client
        .receive(&json!({"type":"input_audio_buffer.committed","item_id":"lost"}))
        .unwrap();
    assert!(matches!(
        client.next().await,
        Some(VoiceEvent::InputCommitted)
    ));
    assert!(matches!(client.next().await, Some(VoiceEvent::InputFailed)));
    client.receive(&json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"lost","transcript":"late","usage":{"seconds":2}})).unwrap();
    assert!(
        matches!(client.events.pop_front(),Some(VoiceEvent::Usage{usage,..}) if usage.voice_ms==Some(2000))
    );
    assert!(client.events.is_empty() && client.pending.is_none());
}

#[tokio::test]
async fn creation_alone_does_not_confirm_the_configuration() {
    let (mut client, mut server) = connected().await;
    for kind in ["session.created", "error"] {
        server
            .send(Message::Text(json!({"type":kind}).to_string()))
            .await
            .unwrap();
    }
    assert!(client.confirm_update().await.is_err());
    server
        .send(Message::Text(json!({"type":"session.updated"}).to_string()))
        .await
        .unwrap();
    client.confirm_update().await.unwrap();
}

#[tokio::test]
async fn voice_bill_owns_each_transcript_and_failed_reply_once() {
    let (mut client, _server) = connected().await;
    client
        .receive(&json!({"type":"input_audio_buffer.committed","item_id":"i"}))
        .unwrap();
    let transcript = json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"i","transcript":" ","usage":{"type":"duration","seconds":1.25}});
    client.receive(&transcript).unwrap();
    client.receive(&transcript).unwrap();
    client.receive(&created("r")).unwrap();
    let failed = json!({"type":"response.done","response":{"id":"r","status":"failed","usage":{"input_tokens":42,"output_tokens":5}}});
    client.receive(&failed).unwrap();
    client.receive(&failed).unwrap();
    let reports: Vec<_> = client
        .events
        .iter()
        .filter_map(|e| match e {
            VoiceEvent::Usage { model, usage } => {
                Some((model.as_deref(), usage.voice_ms, usage.input_tokens))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        reports,
        [
            (Some(transcriber(&opening())), Some(1250), 0),
            (None, None, 42)
        ]
    );
}

#[tokio::test]
async fn voice_bill_drains_late_cancel_and_transcription_on_hangup() {
    let (mut client, mut server) = connected().await;
    client.receive(&created("r")).unwrap();
    let replies = async {
        assert_eq!(written(&mut server).await["type"], "response.cancel");
        for frame in [
            json!({"type":"input_audio_buffer.committed","item_id":"i"}),
            json!({"type":"response.done","response":{"status":"cancelled","id":"r","usage":{"input_tokens":8,"output_tokens":4}}}),
            completed("r"),
            json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"i","usage":{"seconds":0.5},"transcript":"hello"}),
        ] {
            server.send(Message::Text(frame.to_string())).await.unwrap();
        }
        server.close(None).await.unwrap();
    };
    let (events, ()) = tokio::join!(client.close(), replies);
    let reports: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            VoiceEvent::Usage { usage, .. } | VoiceEvent::TalkerTurnEnded { usage, .. } => {
                Some((usage.output_tokens, usage.voice_ms))
            }
            _ => None,
        })
        .collect();
    assert_eq!(reports, [(4, None), (0, Some(500))]);
    assert!(events.iter().any(|event| matches!(
        event,
        VoiceEvent::UserTurnEnded { transcript } if transcript == "hello"
    )));
}

#[tokio::test]
async fn malformed_text_frames_are_skipped_during_setup_and_during_a_call() {
    let (mut client, mut server) = connected().await;
    server
        .send(Message::Text("not json at all".into()))
        .await
        .unwrap();
    server
        .send(Message::Text(json!({"type":"session.updated"}).to_string()))
        .await
        .unwrap();
    client.confirm_update().await.unwrap();

    server
        .send(Message::Text("{truncated".into()))
        .await
        .unwrap();
    server
        .send(Message::Text(
            json!({"type":"input_audio_buffer.speech_started"}).to_string(),
        ))
        .await
        .unwrap();
    assert_eq!(client.next().await, Some(VoiceEvent::CallerStartedSpeaking));
    drop(server);
    assert_eq!(client.next().await, None);
}

#[tokio::test]
async fn closing_flushes_accumulated_preview_deltas_when_completion_never_arrives() {
    let (mut client, mut server) = connected().await;
    client
        .receive(&json!({"type":"input_audio_buffer.committed","item_id":"i1"}))
        .unwrap();
    client
        .receive(&json!({"type":"conversation.item.input_audio_transcription.delta","item_id":"i1","delta":"Check the "}))
        .unwrap();
    client
        .receive(&json!({"type":"conversation.item.input_audio_transcription.delta","item_id":"i1","delta":"<|stream|>calen"}))
        .unwrap();
    assert_eq!(client.next().await, Some(VoiceEvent::InputCommitted));
    assert_eq!(
        client.next().await,
        Some(VoiceEvent::Preview {
            text: "Check the ".to_string()
        })
    );
    assert_eq!(
        client.next().await,
        Some(VoiceEvent::Preview {
            text: "calen".to_string()
        })
    );
    let replies = async {
        server
            .send(Message::Text(
                json!({"type":"conversation.item.input_audio_transcription.delta","item_id":"i1","delta":"dar"})
                    .to_string(),
            ))
            .await
            .unwrap();
        server.close(None).await.unwrap();
    };
    let (events, ()) = tokio::join!(client.close(), replies);
    assert!(
        events.iter().any(|event| matches!(
            event,
            VoiceEvent::UserTurnUnfinished { transcript } if transcript == "Check the calendar"
        )),
        "expected flushed preview deltas on close, got {:?}",
        events
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, VoiceEvent::UserTurnEnded { .. })),
        "unfinalized deltas should not claim a completed turn: {:?}",
        events
    );
}

#[tokio::test]
async fn closing_keeps_only_the_final_transcript_when_completion_follows_deltas() {
    let (mut client, mut server) = connected().await;
    client
        .receive(&json!({"type":"input_audio_buffer.committed","item_id":"i1"}))
        .unwrap();
    client
        .receive(&json!({"type":"conversation.item.input_audio_transcription.delta","item_id":"i1","delta":"Check "}))
        .unwrap();
    let replies = async {
        server
            .send(Message::Text(
                json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"i1","transcript":"Check the calendar"})
                    .to_string(),
            ))
            .await
            .unwrap();
        server.close(None).await.unwrap();
    };
    let (events, ()) = tokio::join!(client.close(), replies);
    let finals: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            VoiceEvent::UserTurnEnded { transcript } => Some(transcript.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(finals, ["Check the calendar"]);
    assert!(!events
        .iter()
        .any(|event| matches!(event, VoiceEvent::UserTurnUnfinished { .. })));
}

#[tokio::test]
async fn closing_drops_preview_deltas_when_transcription_fails_during_close() {
    let (mut client, mut server) = connected().await;
    client
        .receive(&json!({"type":"input_audio_buffer.committed","item_id":"i1"}))
        .unwrap();
    client
        .receive(&json!({"type":"conversation.item.input_audio_transcription.delta","item_id":"i1","delta":"Check "}))
        .unwrap();
    let replies = async {
        server
            .send(Message::Text(
                json!({"type":"conversation.item.input_audio_transcription.failed","item_id":"i1"})
                    .to_string(),
            ))
            .await
            .unwrap();
        server.close(None).await.unwrap();
    };
    let (events, ()) = tokio::join!(client.close(), replies);
    assert!(!events.iter().any(|event| matches!(
        event,
        VoiceEvent::UserTurnUnfinished { .. } | VoiceEvent::UserTurnEnded { .. }
    )));
}

#[tokio::test]
async fn closing_flushes_queued_audio_frames_before_sending_websocket_close() {
    let (mut client, mut server) = connected().await;
    client.push_audio(&[1, 2]).await.unwrap();
    client.push_audio(&[3, 4]).await.unwrap();
    let observe = async {
        let mut seen = Vec::new();
        while let Some(Ok(message)) = server.next().await {
            match message {
                Message::Text(text) => {
                    let frame: Value = serde_json::from_str(&text).unwrap();
                    seen.push(frame["type"].as_str().unwrap().to_string());
                }
                Message::Close(_) => {
                    seen.push("close".to_string());
                    let _ = server.close(None).await;
                    break;
                }
                _ => {}
            }
        }
        seen
    };
    let (_events, seen) = tokio::join!(client.close(), observe);
    assert_eq!(
        seen,
        [
            "input_audio_buffer.append",
            "input_audio_buffer.append",
            "close"
        ]
    );
}

#[tokio::test]
async fn closing_mid_utterance_commits_the_last_words_before_the_websocket_close() {
    let (mut client, mut server) = connected().await;
    client
        .receive(&json!({"type":"input_audio_buffer.speech_started"}))
        .unwrap();
    client.push_audio(&[1, 2]).await.unwrap();
    let observe = async {
        let mut seen = Vec::new();
        while let Some(Ok(message)) = server.next().await {
            match message {
                Message::Text(text) => {
                    let frame: Value = serde_json::from_str(&text).unwrap();
                    let kind = frame["type"].as_str().unwrap().to_string();
                    if kind == "input_audio_buffer.commit" {
                        for reply in [
                            json!({"type":"input_audio_buffer.committed","item_id":"last"}),
                            json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"last","transcript":"call me back"}),
                        ] {
                            server.send(Message::Text(reply.to_string())).await.unwrap();
                        }
                    }
                    seen.push(kind);
                }
                Message::Close(_) => {
                    seen.push("close".to_string());
                    let _ = server.close(None).await;
                    break;
                }
                _ => {}
            }
        }
        seen
    };
    let (events, seen) = tokio::join!(client.close(), observe);
    assert_eq!(
        seen,
        [
            "input_audio_buffer.append",
            "input_audio_buffer.commit",
            "close"
        ]
    );
    assert!(events.iter().any(|event| matches!(
        event,
        VoiceEvent::UserTurnEnded { transcript } if transcript == "call me back"
    )));
}

#[tokio::test]
async fn closing_after_a_committed_utterance_sends_no_extra_commit() {
    let (mut client, mut server) = connected().await;
    for frame in [
        json!({"type":"input_audio_buffer.speech_started"}),
        json!({"type":"input_audio_buffer.committed","item_id":"done"}),
        json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"done","transcript":"bye"}),
    ] {
        client.receive(&frame).unwrap();
    }
    let observe = async {
        let mut seen = Vec::new();
        while let Ok(Some(Ok(message))) =
            tokio::time::timeout(Duration::from_secs(3), server.next()).await
        {
            match message {
                Message::Text(text) => {
                    let frame: Value = serde_json::from_str(&text).unwrap();
                    seen.push(frame["type"].as_str().unwrap().to_string());
                }
                Message::Close(_) => {
                    let _ = server.close(None).await;
                    break;
                }
                _ => {}
            }
        }
        seen
    };
    let (_events, seen) = tokio::join!(client.close(), observe);
    assert!(
        !seen.iter().any(|kind| kind == "input_audio_buffer.commit"),
        "{seen:?}"
    );
}

#[tokio::test]
async fn a_short_uplink_stall_does_not_fail_the_call_or_starve_control_frames() {
    let (mut client, _server) = connected().await;
    client.writer_task.abort();
    let (control_tx, _control_rx) = mpsc::channel(EVENT_QUEUE);
    let (audio_tx, _audio_rx) = mpsc::channel(AUDIO_QUEUE);
    client.writer = control_tx;
    client.audio = audio_tx;
    for _ in 0..EVENT_QUEUE + 16 {
        client.push_audio(&[1, 2]).await.unwrap();
    }
    client.speak("still connected").await.unwrap();
    assert!(!client.failed);
}

#[tokio::test(start_paused = true)]
async fn push_audio_fails_immediately_without_blocking_when_the_audio_queue_fills() {
    let (mut client, _server) = connected().await;
    client.writer_task.abort();
    let (control_tx, _control_rx) = mpsc::channel(EVENT_QUEUE);
    let (audio_tx, _audio_rx) = mpsc::channel(2);
    client.writer = control_tx;
    client.audio = audio_tx;

    client.push_audio(&[1, 2]).await.unwrap();
    client.push_audio(&[3, 4]).await.unwrap();

    let stalled = tokio::time::timeout(Duration::from_millis(1), client.push_audio(&[5, 6]))
        .await
        .expect("push_audio must not block when the audio queue is full");
    assert!(stalled.is_err());
    assert!(client.failed);
}

pub(crate) async fn card_exchange(words: &str, choice: &str) -> Vec<VoiceEvent> {
    let (mut client, mut server) = connected().await;
    client
        .receive(&json!({"type":"input_audio_buffer.speech_started"}))
        .unwrap();
    client
        .receive(&json!({"type":"input_audio_buffer.committed","item_id":"item"}))
        .unwrap();
    client.receive(&json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"item","transcript":words})).unwrap();
    client.finish_caller_reply(true).unwrap();
    let request = written(&mut server).await;
    assert_eq!(request["type"], "response.create");
    client.receive(&json!({"type":"response.created","response":{"id":"r","metadata":request["response"]["metadata"]}})).unwrap();
    client.receive(&json!({"type":"response.function_call_arguments.done","response_id":"r","call_id":"c","name":"answer","arguments":json!({"choice":choice}).to_string()})).unwrap();
    client.receive(&completed("r")).unwrap();
    client.events.drain(..).collect()
}

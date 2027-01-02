use super::*;

fn observe(
    upstream: Upstream,
    path: &str,
    request: &[u8],
    status: StatusCode,
    headers: &HeaderMap,
    reply: &[u8],
) -> Option<ObservedCall> {
    let mut wire = reqwest::Request::new(
        Method::POST,
        Url::parse(&format!("https://example.test/{path}")).unwrap(),
    );
    *wire.body_mut() = Some(request.to_vec().into());
    RequestEvidence::on_wire(&wire)
        .for_upstream(upstream, path, request)?
        .observe(status, headers, reply)
}

#[test]
fn recognizes_model_provider_hosts_without_accepting_lookalikes() {
    for (host, provider) in [
        ("api.openai.com", Provider::Openai),
        ("api.anthropic.com", Provider::Anthropic),
        ("openrouter.ai", Provider::OpenRouter),
        ("api.x.ai", Provider::XAi),
        ("api.typesafe.ai", Provider::Typesafe),
        ("europe-west1-aiplatform.googleapis.com", Provider::Vertex),
        ("aiplatform.eu.rep.googleapis.com", Provider::Vertex),
        ("generativelanguage.googleapis.com", Provider::GoogleAi),
    ] {
        let url = Url::parse(&format!("https://{host}/v1")).unwrap();
        assert_eq!(model_host_provider(&url), Some(provider));
        let lookalike = Url::parse(&format!("https://{host}.example.test/v1")).unwrap();
        assert_eq!(model_host_provider(&lookalike), None);
    }
    assert!(Upstream::direct("http://127.0.0.1:8080").is_none());
    assert!(Upstream::direct("not a URL").is_none());
}

#[test]
fn only_the_providers_invocation_endpoints_count_as_models() {
    let openai = Upstream::Direct(Provider::Openai);
    let gemini = Upstream::Direct(Provider::GoogleAi);
    for (upstream, path) in [
        (openai, "v1/threads/example/messages"),
        (openai, "v1/models"),
        (openai, "v1/systemone"),
        (gemini, "v1beta/models/gemini:countTokens"),
        (
            Upstream::Direct(Provider::Anthropic),
            "v1/messages/count_tokens",
        ),
    ] {
        let reply_with_unrelated_counts = br#"{"usage":{"input_tokens":100}}"#;
        assert!(
            observe(
                upstream,
                path,
                b"{}",
                StatusCode::OK,
                &HeaderMap::new(),
                reply_with_unrelated_counts
            )
            .is_none(),
            "{path}"
        );
    }
    for (upstream, path) in [
        (openai, "v1/responses"),
        (
            Upstream::Direct(Provider::OpenRouter),
            "api/v1/chat/completions",
        ),
        (Upstream::Direct(Provider::Typesafe), "v1/systemone"),
        (gemini, "v1beta/models/gemini:generateContent"),
        (
            Upstream::Direct(Provider::Vertex),
            "v1/projects/p/locations/global/publishers/anthropic/models/claude:streamRawPredict",
        ),
    ] {
        let result = observe(
            upstream,
            path,
            b"{}",
            StatusCode::OK,
            &HeaderMap::new(),
            b"{}",
        )
        .unwrap();
        assert_eq!(result.usage, CallUsage::CostUnknown, "{path}");
    }
}

#[test]
fn preserves_requested_model_served_model_and_request_id() {
    let mut headers = HeaderMap::new();
    headers.insert("x-request-id", "req_test".parse().unwrap());
    let reply = br#"{"model":"gpt-6.1-2026","usage":{"prompt_tokens":30,"completion_tokens":4}}"#;
    let openai = Upstream::Direct(Provider::Openai);
    let call = observe(
        openai,
        "v1/chat/completions",
        br#"{"model":"gpt-6.1"}"#,
        StatusCode::OK,
        &headers,
        reply,
    )
    .unwrap();
    assert_eq!(call.model, "gpt-6.1");
    assert_eq!(call.detail.served_model.as_deref(), Some("gpt-6.1-2026"));
    assert_eq!(call.detail.request_id.as_deref(), Some("req_test"));
    assert_eq!(call.detail.provider, Some(Provider::Openai.into()));
    let usage = call.usage.api_usage().unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (30, 4));
    let fallback = observe(
        openai,
        "v1/responses",
        b"{}",
        StatusCode::OK,
        &HeaderMap::new(),
        reply,
    )
    .unwrap();
    assert_eq!(fallback.model, "gpt-6.1-2026");
    assert_eq!(fallback.detail.request_id, None);
}

#[test]
fn gateway_stream_keeps_the_named_provider_for_managed_telemetry() {
    for served in [None, Some("claude-haiku-5-5-2026")] {
        let model = served.map_or(String::new(), |model| format!("\"model\":\"{model}\","));
        let reply = format!("data: {{\"type\":\"message_start\",\"message\":{{{model}\"usage\":{{\"input_tokens\":7}}}}}}\n\ndata: {{\"type\":\"message_delta\",\"usage\":{{\"output_tokens\":9}}}}\n\n");
        let call = observe(
            Upstream::Builtin(Provider::ClaudeGateway),
            "messages",
            br#"{"model":"claude-haiku-5-5"}"#,
            StatusCode::OK,
            &HeaderMap::new(),
            reply.as_bytes(),
        )
        .unwrap();
        assert_eq!(call.model, "claude-haiku-5-5");
        assert_eq!(call.detail.served_model.as_deref(), served);
        assert_eq!(call.detail.provider, Some(Provider::ClaudeGateway.into()));
        let usage = call.usage.api_usage().unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (7, 9));
    }
}

#[test]
fn uses_the_model_from_vertex_or_gemini_paths_and_the_version_from_usage() {
    for (provider, path) in [
        (
            Provider::Vertex,
            "v1/projects/p/locations/global/publishers/google/models/gemini-flash:generateContent",
        ),
        (
            Provider::GoogleAi,
            "models/gemini-flash:streamGenerateContent",
        ),
    ] {
        let reply = br#"[{"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":1}},{"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":9},"modelVersion":"gemini-flash-002"}]"#;
        let call = observe(
            Upstream::Direct(provider),
            path,
            b"{}",
            StatusCode::OK,
            &HeaderMap::new(),
            reply,
        )
        .unwrap();
        assert_eq!(call.model, "gemini-flash");
        assert_eq!(
            call.detail.served_model.as_deref(),
            Some("gemini-flash-002")
        );
        let usage = call.usage.api_usage().unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (20, 9));
    }
}

#[test]
fn an_encoded_model_path_is_recorded_under_the_decoded_model() {
    for (tail, model) in [
        (
            "claude-opus-4-8%40default:rawPredict",
            "claude-opus-4-8@default",
        ),
        (
            "claude-opus-4-8%40default%3ArawPredict",
            "claude-opus-4-8@default",
        ),
        ("family%2Fclaude:rawPredict", "family/claude"),
    ] {
        let call = observe(
            Upstream::Builtin(Provider::Vertex),
            &format!("v1/projects/p/locations/global/publishers/anthropic/models/{tail}"),
            b"{}",
            StatusCode::OK,
            &HeaderMap::new(),
            br#"{"usage":{"input_tokens":3,"output_tokens":5}}"#,
        )
        .unwrap_or_else(|| panic!("{tail} was not recorded"));
        assert_eq!(call.model, model, "{tail}");
    }
}

#[test]
fn an_encoded_endpoint_still_counts_as_a_model_call() {
    for path in [
        "v1/chat%2Fcompletions",
        "v1/chat/completions%2F",
        "v1/audio%2Fspeech",
        "v1/audio/speech%2F",
    ] {
        let call = observe(
            Upstream::Direct(Provider::Openai),
            path,
            br#"{"model":"gpt-6.1"}"#,
            StatusCode::OK,
            &HeaderMap::new(),
            b"{}",
        );
        assert!(call.is_some(), "{path}");
    }
    for path in ["/v1/audio%2Fspeech", "/v1/audio/speech%2F"] {
        assert!(
            is_openai_speech(crate::llm::OPENAI_DEFAULT_BASE_URL, path),
            "{path}"
        );
    }
}

#[test]
fn speech_uses_reported_tokens_or_forwarded_characters_but_never_both() {
    let stream = b"data: {\"type\":\"speech.audio.done\",\"usage\":{\"input_tokens\":2,\"output_tokens\":48}}\n\n";
    for (model, input, output) in [
        ("tts-1", 11, 0),
        ("tts-1-hd", 11, 0),
        ("gpt-4o-mini-tts", 2, 48),
    ] {
        let request = serde_json::json!({"model": model, "input": "Héllo wörld"}).to_string();
        let call = observe(
            Upstream::Builtin(Provider::Openai),
            "v1/audio/speech",
            request.as_bytes(),
            StatusCode::OK,
            &HeaderMap::new(),
            stream,
        )
        .unwrap();
        assert_eq!(call.model, model);
        let usage = call.usage.api_usage().unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (input, output));
    }
}

#[test]
fn openai_decisions_calls_are_metered() {
    let request = br#"{"model":"gpt-6-luna","input":"state","questions":[]}"#;
    let reply = br#"{"answers":[],"usage":{"input_tokens":18,"output_tokens":4}}"#;
    let call = observe(
        Upstream::Builtin(Provider::Openai),
        "v1/decisions",
        request,
        StatusCode::OK,
        &HeaderMap::new(),
        reply,
    )
    .unwrap();
    assert_eq!(call.model, "gpt-6-luna");
    let usage = call.usage.api_usage().unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (18, 4));
}

#[test]
fn multipart_model_requests_recover_the_form_model_name() {
    let body = concat!(
        "--boundary123\r\n",
        "Content-Disposition: form-data; name=\"image\"; filename=\"a.png\"\r\n",
        "Content-Type: image/png\r\n\r\n",
        "PNGDATA\r\n",
        "--boundary123\r\n",
        "Content-Disposition: form-data; name=\"model\"\r\n\r\n",
        "gpt-image-1\r\n",
        "--boundary123--\r\n",
    );
    let reply = br#"{"data":[],"usage":{"input_tokens":50,"output_tokens":120}}"#;
    let call = observe(
        Upstream::Direct(Provider::Openai),
        "v1/images/edits",
        body.as_bytes(),
        StatusCode::OK,
        &HeaderMap::new(),
        reply,
    )
    .unwrap();
    assert_eq!(call.model, "gpt-image-1");
    let usage = call.usage.api_usage().unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (50, 120));
}

#[test]
fn redirected_requests_attribute_usage_to_the_final_url_model() {
    let initial = Url::parse(
        "https://europe-west1-aiplatform.googleapis.com/v1/projects/p/locations/global/publishers/google/models/gemini-old:generateContent",
    )
    .unwrap();
    let redirected = Url::parse(
        "https://europe-west1-aiplatform.googleapis.com/v1/projects/p/locations/global/publishers/google/models/gemini-new:generateContent",
    )
    .unwrap();
    let wire = reqwest::Request::new(Method::POST, initial);
    let evidence = RequestEvidence::on_wire(&wire).after_response(&Method::POST, &redirected);
    let reply = br#"{"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":3}}"#;
    let call = evidence
        .for_upstream(Upstream::Direct(Provider::Vertex), wire.url().path(), b"{}")
        .unwrap()
        .observe(StatusCode::OK, &HeaderMap::new(), reply)
        .unwrap();
    assert_eq!(call.model, "gemini-new");
    let usage = call.usage.api_usage().unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (11, 3));
}

#[test]
fn multipart_model_ignores_inline_boundary_text_inside_earlier_fields() {
    let body = concat!(
        "--boundary123\r\n",
        "Content-Disposition: form-data; name=\"prompt\"\r\n\r\n",
        "show --boundary123 here\r\n",
        "--boundary123 extra text on line\r\n",
        "--boundary123\r\n",
        "Content-Disposition: form-data; name=\"model\"\r\n\r\n",
        "gpt-image-2\r\n",
        "--boundary123--\r\n",
    );
    let reply = br#"{"data":[],"usage":{"input_tokens":50,"output_tokens":120}}"#;
    let call = observe(
        Upstream::Direct(Provider::Openai),
        "v1/images/edits",
        body.as_bytes(),
        StatusCode::OK,
        &HeaderMap::new(),
        reply,
    )
    .unwrap();
    assert_eq!(call.model, "gpt-image-2");
}

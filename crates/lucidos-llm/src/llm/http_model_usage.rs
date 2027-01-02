//! Accounting for model calls made over Lucidos' generic HTTP transports.

use std::borrow::Cow;

use crate::engine::AuxCapture;
use lucidos_diagnostic_log::{line, private};
use lucidos_events::engine::thread_events::aux_capture::CallDetail;
use lucidos_events::engine::thread_events::billing_provider::BillingProvider;
use lucidos_events::llm::api_usage::ApiUsage;
use lucidos_events::llm::usage_wire::{CallUsage, UsageReader};
use reqwest::header::{HeaderMap, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Method, StatusCode, Url};
use serde_json::Value;

use BillingProvider as Provider;

fn host_of(url: &str) -> Option<String> {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
}

const DIRECT_PROVIDERS: &[(Provider, &str)] = &[
    (Provider::Anthropic, crate::llm::ANTHROPIC_API_BASE_URL),
    (Provider::Openai, crate::llm::OPENAI_DEFAULT_BASE_URL),
    (Provider::OpenRouter, crate::llm::OPENROUTER_BASE_URL),
    (
        Provider::Typesafe,
        crate::llm::judgment::TYPESAFE_API_BASE_URL,
    ),
    (Provider::XAi, crate::llm::XAI_BASE_URL),
];

pub fn default_model_base_url(provider: Provider) -> Option<&'static str> {
    DIRECT_PROVIDERS
        .iter()
        .find_map(|&(kind, url)| (kind == provider).then_some(url))
}

pub fn model_host_provider(url: &Url) -> Option<Provider> {
    let host = url.host_str()?;
    if host == "generativelanguage.googleapis.com" {
        return Some(Provider::GoogleAi);
    }
    if crate::llm::vertex_defaults::is_vertex_host(host) {
        return Some(Provider::Vertex);
    }
    DIRECT_PROVIDERS
        .iter()
        .find_map(|&(provider, url)| (host_of(url)?.as_str() == host).then_some(provider))
}

#[derive(Clone, Copy)]
pub enum Upstream {
    Builtin(Provider),
    Direct(Provider),
}

impl Upstream {
    pub fn direct(url: &str) -> Option<Self> {
        model_host_provider(&Url::parse(url).ok()?).map(Self::Direct)
    }

    fn billing_provider(self, auth: Option<AnthropicAuth>) -> Option<Provider> {
        match self {
            Self::Direct(Provider::Anthropic) => match auth? {
                AnthropicAuth::ApiKey => Some(Provider::Anthropic),
                AnthropicAuth::Bearer => Some(Provider::AnthropicSubscription),
            },
            Self::Builtin(provider) | Self::Direct(provider) => Some(provider),
        }
    }
}

/// INVARIANT: Evidence from the final outbound attempt. Keep no header values,
/// URL parameters, or other credentials in this record.
#[derive(Clone)]
pub struct RequestEvidence {
    invocation: Option<Invocation>,
    anthropic_auth: Option<AnthropicAuth>,
    speech_characters: Option<u32>,
    final_path: Option<String>,
}

impl RequestEvidence {
    pub fn on_wire(request: &reqwest::Request) -> Self {
        let invocation = Invocation::on_wire(request.method(), request.url().path());
        let speech_characters = if matches!(invocation, Some(Invocation::Speech)) {
            request
                .body()
                .and_then(reqwest::Body::as_bytes)
                .and_then(speech_characters)
        } else {
            None
        };
        Self {
            invocation,
            anthropic_auth: AnthropicAuth::from_headers(request.headers()),
            speech_characters,
            final_path: None,
        }
    }

    /// Record the path of the final URL after any HTTP redirect, without retaining
    /// query parameters or credentials.
    pub fn after_response(mut self, method: &Method, final_url: &Url) -> Self {
        let path = final_url.path();
        self.invocation = Invocation::on_wire(method, path);
        self.final_path = Some(path.to_owned());
        self
    }

    pub fn for_upstream<'a>(
        self,
        upstream: Upstream,
        path: &'a str,
        body: &'a [u8],
    ) -> Option<ModelRequest<'a>> {
        let invocation = self.invocation?;
        if matches!(upstream, Upstream::Direct(provider) if !invocation.served_by(provider)) {
            return None;
        }
        let provider = upstream.billing_provider(self.anthropic_auth);
        let path = match self.final_path {
            Some(final_path) => Cow::Owned(final_path),
            None => Cow::Borrowed(path),
        };
        Some(ModelRequest {
            provider,
            speech_characters: self
                .speech_characters
                .filter(|_| provider == Some(Provider::Openai)),
            path,
            body,
        })
    }
}

#[derive(Clone, Copy)]
enum AnthropicAuth {
    ApiKey,
    Bearer,
}

impl AnthropicAuth {
    fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let sole_key = headers.get_all("x-api-key");
        let authorization = headers.get_all(AUTHORIZATION);
        let mut keys = sole_key.iter();
        let mut auth = authorization.iter();
        match (keys.next(), auth.next()) {
            (Some(key), None) if keys.next().is_none() && single_credential(key.to_str().ok()?) => {
                Some(Self::ApiKey)
            }
            (None, Some(value)) if auth.next().is_none() => {
                let (scheme, credential) = value.to_str().ok()?.split_once(' ')?;
                (scheme.eq_ignore_ascii_case("bearer") && single_credential(credential))
                    .then_some(Self::Bearer)
            }
            _ => None,
        }
    }
}

fn single_credential(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && !value
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte == b',')
}

#[derive(Clone, Copy)]
enum Invocation {
    Messages,
    OpenAi,
    Speech,
    Google,
    SystemOne,
}

impl Invocation {
    fn on_wire(method: &Method, path: &str) -> Option<Self> {
        if *method != Method::POST {
            return None;
        }
        let path = path.trim_end_matches('/');
        let decoded = percent_decoded(path);
        let whole = decoded.trim_end_matches('/');
        let endpoint = whole
            .rsplit_once("/v1/")
            .map_or(whole.trim_start_matches('/'), |(_, endpoint)| endpoint);
        match endpoint {
            "messages" => Some(Self::Messages),
            SPEECH_PATH => Some(Self::Speech),
            "systemone" => Some(Self::SystemOne),
            "responses"
            | "responses/compact"
            | "chat/completions"
            | "completions"
            | "decisions"
            | "embeddings"
            | "audio/transcriptions"
            | "audio/translations"
            | "images/generations"
            | "images/edits"
            | "images/variations" => Some(Self::OpenAi),
            _ if path.rsplit_once('/').is_some_and(|(scope, tail)| {
                scope.rsplit('/').next() == Some("models")
                    && percent_decoded(tail)
                        .split_once(':')
                        .is_some_and(|(model, action)| {
                            !model.is_empty()
                                && matches!(
                                    action,
                                    "generateContent"
                                        | "streamGenerateContent"
                                        | "rawPredict"
                                        | "streamRawPredict"
                                        | "predict"
                                        | "embedContent"
                                        | "batchEmbedContents"
                                )
                        })
            }) =>
            {
                Some(Self::Google)
            }
            _ => None,
        }
    }

    fn served_by(self, provider: Provider) -> bool {
        match self {
            Self::Messages => matches!(provider, Provider::Anthropic | Provider::OpenRouter),
            Self::OpenAi | Self::Speech => matches!(
                provider,
                Provider::Openai | Provider::OpenRouter | Provider::XAi
            ),
            Self::Google => matches!(provider, Provider::Vertex | Provider::GoogleAi),
            Self::SystemOne => matches!(provider, Provider::Typesafe | Provider::OpenRouter),
        }
    }
}

const SPEECH_PATH: &str = "audio/speech";

/// The reading an upstream takes of `encoded`. A malformed escape stays as written.
fn percent_decoded(encoded: &str) -> Cow<'_, str> {
    urlencoding::decode(encoded).unwrap_or(Cow::Borrowed(encoded))
}

pub fn is_openai_speech(base_url: &str, path: &str) -> bool {
    let openai = host_of(crate::llm::OPENAI_DEFAULT_BASE_URL);
    let path = percent_decoded(path);
    let path = path.trim_matches('/');
    host_of(base_url) == openai
        && (path == SPEECH_PATH
            || path
                .strip_suffix(SPEECH_PATH)
                .is_some_and(|prefix| prefix.ends_with('/')))
}

pub fn is_per_character_speech(model: &str) -> bool {
    model.starts_with("tts-1")
}

fn speech_characters(body: &[u8]) -> Option<u32> {
    let request: Value = serde_json::from_slice(body).ok()?;
    let model = request.get("model")?.as_str()?;
    is_per_character_speech(model).then(|| {
        let characters = request
            .get("input")
            .and_then(Value::as_str)
            .map_or(0, |input| input.chars().count());
        u32::try_from(characters).unwrap_or(u32::MAX)
    })
}

pub struct ModelRequest<'a> {
    provider: Option<Provider>,
    speech_characters: Option<u32>,
    path: Cow<'a, str>,
    body: &'a [u8],
}

impl ModelRequest<'_> {
    /// Observe only a reply the transport has already finished reading.
    pub fn observe(
        self,
        status: StatusCode,
        headers: &HeaderMap,
        reply: &[u8],
    ) -> Option<ObservedCall> {
        let (usage, served_model) =
            if let Some(characters) = self.speech_characters.filter(|_| status.is_success()) {
                // The price card for this model uses input characters, not tokens.
                (
                    CallUsage::Known(ApiUsage {
                        input_tokens: characters,
                        ..ApiUsage::default()
                    }),
                    None,
                )
            } else {
                let read = UsageReader::read_complete(reply);
                (read.usage, read.served_model)
            };
        if usage == CallUsage::CostUnknown && !status.is_success() {
            return None;
        }
        let request: Option<Value> = serde_json::from_slice(self.body).ok();
        let model_in_path = requested_model_in_path(&self.path);
        let model = request
            .as_ref()
            .and_then(|body| body.get("model")?.as_str())
            .filter(|model| !model.is_empty())
            .or_else(|| requested_model_in_multipart(self.body))
            .or(model_in_path.as_deref())
            .or(served_model.as_deref())
            .unwrap_or_default()
            .to_owned();
        if usage == CallUsage::CostUnknown {
            let content_type = headers
                .get(CONTENT_TYPE)
                .map_or("missing", |header| header.to_str().unwrap_or("invalid"));
            lucidos_store::typed_log_line("HttpModelUsage", line!(
                "WARNING: no model usage: model={model} provider={provider} status={status} content_type={content_type}",
                model = private(&model),
                provider = private(self.provider.map_or("unknown", Provider::id)),
                status = status.as_u16(),
                content_type = private(content_type),
            ));
        }
        Some(ObservedCall {
            model,
            request_chars: String::from_utf8_lossy(self.body).chars().count(),
            usage,
            detail: CallDetail {
                provider: self.provider.map(Into::into),
                served_model,
                request_id: crate::llm::call_trace::request_id_of(headers),
                ..CallDetail::default()
            },
        })
    }
}

fn requested_model_in_path(path: &str) -> Option<String> {
    let (_, after) = path.rsplit_once("models/")?;
    let segment = percent_decoded(after.split('/').next()?);
    let model = segment.split(':').next()?;
    (!model.is_empty()).then(|| model.to_owned())
}

fn requested_model_in_multipart(body: &[u8]) -> Option<&str> {
    if !body.starts_with(b"--") {
        return None;
    }
    let line_end = body.iter().position(|&b| b == b'\n')?;
    let boundary = trim_trailing_linear_ws(
        body[..line_end]
            .strip_suffix(b"\r")
            .unwrap_or(&body[..line_end]),
    );
    if boundary.len() <= 2 {
        return None;
    }
    let mut rest = &body[line_end + 1..];
    while !rest.is_empty() {
        let next = find_multipart_boundary(rest, boundary)?;
        let part = &rest[..next];
        if let Some((headers, value)) = split_multipart_part(part) {
            if is_model_disposition(headers) {
                let model = std::str::from_utf8(value).ok()?.trim();
                if !model.is_empty() {
                    return Some(model);
                }
            }
        }
        let after = &rest[next + boundary.len()..];
        if after.starts_with(b"--") {
            break;
        }
        let after = trim_leading_linear_ws(after);
        if let Some(next_rest) = after.strip_prefix(b"\r\n") {
            rest = next_rest;
        } else if let Some(next_rest) = after.strip_prefix(b"\n") {
            rest = next_rest;
        } else {
            break;
        }
    }
    None
}

fn find_multipart_boundary(rest: &[u8], boundary: &[u8]) -> Option<usize> {
    let mut pos = 0;
    while pos <= rest.len() {
        if rest[pos..].starts_with(boundary)
            && is_multipart_boundary_end(&rest[pos + boundary.len()..])
        {
            return Some(pos);
        }
        let nl = rest[pos..].iter().position(|&b| b == b'\n')?;
        pos += nl + 1;
    }
    None
}

fn is_multipart_boundary_end(after: &[u8]) -> bool {
    if after.starts_with(b"--") {
        return true;
    }
    let after = trim_leading_linear_ws(after);
    after.is_empty() || after.starts_with(b"\r\n") || after.starts_with(b"\n")
}

fn trim_leading_linear_ws(mut bytes: &[u8]) -> &[u8] {
    while let Some((&b, tail)) = bytes.split_first() {
        if matches!(b, b' ' | b'\t') {
            bytes = tail;
        } else {
            break;
        }
    }
    bytes
}

fn trim_trailing_linear_ws(mut bytes: &[u8]) -> &[u8] {
    while let Some((&b, head)) = bytes.split_last() {
        if matches!(b, b' ' | b'\t') {
            bytes = head;
        } else {
            break;
        }
    }
    bytes
}

fn split_multipart_part(part: &[u8]) -> Option<(&[u8], &[u8])> {
    if let Some(idx) = part.windows(4).position(|w| w == b"\r\n\r\n") {
        let value = part[idx + 4..]
            .strip_suffix(b"\r\n")
            .unwrap_or(&part[idx + 4..]);
        return Some((&part[..idx], value));
    }
    if let Some(idx) = part.windows(2).position(|w| w == b"\n\n") {
        let value = part[idx + 2..]
            .strip_suffix(b"\n")
            .unwrap_or(&part[idx + 2..]);
        return Some((&part[..idx], value));
    }
    None
}

fn is_model_disposition(headers: &[u8]) -> bool {
    let Ok(headers) = std::str::from_utf8(headers) else {
        return false;
    };
    headers.lines().any(|line| {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        name.trim().eq_ignore_ascii_case("content-disposition")
            && value.split(';').any(|param| {
                let Some((k, v)) = param.split_once('=') else {
                    return false;
                };
                k.trim().eq_ignore_ascii_case("name") && v.trim().trim_matches('"') == "model"
            })
    })
}

pub struct ObservedCall {
    model: String,
    request_chars: usize,
    usage: CallUsage,
    detail: CallDetail,
}

impl ObservedCall {
    pub async fn record(self, capture: &AuxCapture) {
        capture
            .record_usage_detailed(
                &self.model,
                self.request_chars,
                self.usage.api_usage(),
                self.detail,
            )
            .await;
    }
}

#[cfg(test)]
#[path = "http_model_usage_tests.rs"]
mod tests;

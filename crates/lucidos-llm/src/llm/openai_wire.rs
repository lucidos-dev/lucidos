use super::model_registry::gpt_major_version;
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const OPENAI_DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
pub const SESSION_ID_HEADER: &str = "session-id";
pub const CLIENT_REQUEST_ID_HEADER: &str = "x-client-request-id";
pub const PROMPT_CACHE_KEY_FIELD: &str = "prompt_cache_key";

/// INVARIANT: GPT-5+ and OpenAI coding models use the Responses API; all others use Chat Completions.
///
/// The GPT half reads the id's major version through
/// [`gpt_major_version`] rather than matching `gpt-5`. The literal spelling
/// sent `gpt-6-astra` to Chat Completions, which is the wrong endpoint for it,
/// and the same would happen to every family after it.
pub fn uses_responses_api(model: &str) -> bool {
    model.contains("codex") || gpt_major_version(model).is_some_and(|major| major >= 5)
}

pub const MAX_EXPLICIT_BREAKPOINTS: usize = 4;

/// INVARIANT: A UUIDv8 keeps affinity stable across processes without exposing the thread id.
pub fn thread_affinity_key(thread_id: Uuid) -> String {
    let mut hash = Sha256::new();
    hash.update(b"lucidos:openai-responses-affinity:v1:");
    hash.update(thread_id.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash.finalize()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).to_string()
}

pub fn responses_affinity_headers(key: &str) -> [(&'static str, &str); 2] {
    [(SESSION_ID_HEADER, key), (CLIENT_REQUEST_ID_HEADER, key)]
}

pub fn apply_responses_affinity_headers(
    builder: reqwest::RequestBuilder,
    key: &str,
) -> reqwest::RequestBuilder {
    responses_affinity_headers(key)
        .into_iter()
        .fold(builder, |builder, (name, value)| {
            builder.header(name, value)
        })
}

pub fn apply_responses_affinity_body(body: &mut Value, key: &str) {
    body[PROMPT_CACHE_KEY_FIELD] = key.into();
}

pub fn prompt_cache_key_of(body: &Value) -> Option<&str> {
    body.get(PROMPT_CACHE_KEY_FIELD).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn thread_affinity_has_a_stable_opaque_wire_value() {
        let thread = Uuid::parse_str("a15e8a84-e24a-448a-8d9f-ccb9da8e6170").unwrap();
        let key = thread_affinity_key(thread);
        assert_eq!(key, "3f093df7-ce0c-833e-8a32-d3fe6212dcbd");
        assert_eq!(key, thread_affinity_key(thread));
        assert_ne!(key, thread_affinity_key(Uuid::nil()));
        assert!(!key.contains(&thread.to_string()));
        assert!(!key.contains(&thread.simple().to_string()));
        assert!(key.is_ascii() && key.len() <= 64);
    }

    #[test]
    fn affinity_overwrites_the_body_key_and_matches_both_headers() {
        let key = thread_affinity_key(Uuid::nil());
        let mut body = json!({});
        assert_eq!(prompt_cache_key_of(&body), None);
        body[PROMPT_CACHE_KEY_FIELD] = json!("supplied-by-client");
        apply_responses_affinity_body(&mut body, &key);
        assert_eq!(prompt_cache_key_of(&body), Some(key.as_str()));

        let request = apply_responses_affinity_headers(
            reqwest::Client::new().post(OPENAI_DEFAULT_BASE_URL),
            &key,
        )
        .build()
        .unwrap();
        assert_eq!(request.headers()[SESSION_ID_HEADER], key.as_str());
        assert_eq!(request.headers()[CLIENT_REQUEST_ID_HEADER], key.as_str());
    }
}

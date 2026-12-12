use crate::llm::model_registry::ProviderKind;
use serde::Serialize;
use std::time::Duration;

/// INVARIANT: Build the `generationConfig.thinkingConfig` for a Gemini call. Gemini 3.x and 4
/// models get a thinking config; everything else returns `None` (unchanged).
///
/// Gemini 3.x and 4 expect `thinkingLevel`. The deprecated `thinkingBudget`
/// can return 400 or degrade quality. With `includeThoughts`, the response
/// marks deliberation as `thought:true` so the reply mapper can strip it.
pub fn gemini_generation_config(
    model: &str,
    reasoning_effort: Option<&str>,
) -> Option<VertexGenerationConfig> {
    if !model.starts_with("gemini-3")
        && crate::llm::model_registry::unified_output_limit(model).is_none()
    {
        return None;
    }
    Some(VertexGenerationConfig {
        max_output_tokens: crate::llm::model_registry::unified_output_limit(model),
        thinking_config: VertexThinkingConfig {
            thinking_level: reasoning_effort.map(|effort| gemini_thinking_level(model, effort)),
            include_thoughts: true,
        },
    })
}

pub fn sdk_request_defaults(model: &str, effort: Option<&str>) -> serde_json::Value {
    let mut body = serde_json::json!({});
    if let Some(config) = gemini_generation_config(model, effort) {
        body["generationConfig"] =
            serde_json::to_value(config).expect("generation config serializes");
    }
    serde_json::json!({ "body": body, "headers": {} })
}

pub fn gemini_thinking_level(model: &str, effort: &str) -> &'static str {
    let flash = model.contains("flash");
    match effort {
        "none" => {
            if flash && !crate::llm::reasoning::always_reasons(model) {
                "minimal"
            } else {
                "low"
            }
        }
        "low" => "low",
        "medium" => {
            if flash || crate::llm::model_registry::unified_output_limit(model).is_some() {
                "medium"
            } else {
                "high"
            }
        }
        "xhigh" | "max"
            if crate::llm::reasoning::supported_efforts(ProviderKind::Vertex, model)
                .contains(&"xhigh") =>
        {
            "xhigh"
        }
        _ => "high",
    }
}

#[derive(Serialize)]
pub struct VertexGenerationConfig {
    #[serde(rename = "maxOutputTokens", skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<usize>,
    #[serde(rename = "thinkingConfig")]
    thinking_config: VertexThinkingConfig,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VertexThinkingConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_level: Option<&'static str>,
    /// INVARIANT: When true, Gemini returns its deliberation as `thought:true` parts that
    /// `build_gemini_llm_response` strips — otherwise Flash narrates its
    /// reasoning in the ordinary answer text.
    include_thoughts: bool,
}

pub type LocationHandle = std::sync::Arc<std::sync::RwLock<String>>;

pub fn location_handle(initial: String) -> LocationHandle {
    std::sync::Arc::new(std::sync::RwLock::new(initial))
}

pub fn read_location(handle: &LocationHandle) -> String {
    handle.read().map(|g| g.clone()).unwrap_or_else(|e| {
        crate::log_legacy!(
            "[Vertex] location lock poisoned, falling back to global: {}",
            e
        );
        "global".to_string()
    })
}

/// INVARIANT: Derive the Vertex AI API host for a given `location`.
///
/// Three cases, because Vertex serves them on different hosts:
/// - `global` → the default `aiplatform.googleapis.com`.
/// - A **multi-region** (`us`, `eu`) → the dedicated
///   `aiplatform.{location}.rep.googleapis.com` host. Multi-regions are NOT
///   served by the default host nor by a `{location}-aiplatform.googleapis.com`
///   regional host — hitting those 404s with a Google robot HTML page.
/// - Any specific region (e.g. `europe-west1`) →
///   `{location}-aiplatform.googleapis.com`.
///
/// A location the caller made up falls back to `global`, loudly. `vertex_region`
/// is an ordinary settable preference, so this string is caller data, and it is
/// interpolated straight into a host. Left alone, `evil.test#` builds
/// `https://evil.test#-aiplatform.googleapis.com`, whose host is `evil.test`,
/// and a live ADC access token follows it there.
pub fn vertex_host(location: &str) -> String {
    let lowered = location.to_ascii_lowercase();
    let location = well_formed_location(&lowered);
    if location == "global" {
        VERTEX_GLOBAL_HOST.to_string()
    } else if is_multi_region(location) {
        format!("aiplatform.{}{}", location, VERTEX_MULTI_REGION_SUFFIX)
    } else {
        format!("{}-{}", location, VERTEX_GLOBAL_HOST)
    }
}

pub const GROUNDING_MODEL: &str = "gemini-3.1-flash-lite";

pub const GLOBAL_LOCATION: &str = "global";

/// The method of a Google publisher model that returns one whole answer.
pub const GENERATE_CONTENT: &str = "generateContent";

/// How long one whole, non-streamed call to Vertex may take.
pub const WHOLE_CALL_TIMEOUT: Duration = Duration::from_secs(900);

/// Whether Google publishes `model` at the global location only.
pub fn region_is_pinned(model: &str) -> bool {
    !super::claude_model::is_vertex_claude_model(model)
        && (model.starts_with("gemini-3")
            || crate::llm::model_registry::unified_output_limit(model).is_some())
}

pub fn google_model_url_at(project_id: &str, location: &str, model: &str, method: &str) -> String {
    format!(
        "https://{}/v1/projects/{}/locations/{}/publishers/google/models/{}:{}",
        vertex_host(location),
        project_id,
        location,
        model,
        method
    )
}

/// The URL of `method` on the Google publisher model `model`.
///
/// INVARIANT: A model published only globally ignores `location`. The configured
/// region is the chat region, and it may serve no Google model at all.
pub fn google_model_url(project_id: &str, location: &str, model: &str, method: &str) -> String {
    let location = if region_is_pinned(model) {
        GLOBAL_LOCATION
    } else {
        location
    };
    google_model_url_at(project_id, location, model, method)
}

/// The URL of `method` (`streamRawPredict` or `rawPredict`) on the Anthropic
/// publisher model `model`.
pub fn anthropic_model_url(project_id: &str, location: &str, model: &str, method: &str) -> String {
    format!(
        "https://{}/v1/projects/{}/locations/{}/publishers/anthropic/models/{}:{}",
        vertex_host(location),
        project_id,
        location,
        model,
        method
    )
}

const VERTEX_GLOBAL_HOST: &str = "aiplatform.googleapis.com";
const VERTEX_MULTI_REGION_SUFFIX: &str = ".rep.googleapis.com";

pub fn is_vertex_host(host: &str) -> bool {
    host == VERTEX_GLOBAL_HOST
        || host.ends_with(&format!("-{VERTEX_GLOBAL_HOST}"))
        || (host.starts_with("aiplatform.") && host.ends_with(VERTEX_MULTI_REGION_SUFFIX))
}

fn well_formed_location(location: &str) -> &str {
    let ok = !location.is_empty()
        && location
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        return location;
    }
    crate::log_legacy!(
        "[Vertex] refusing malformed region {:?}; using global instead",
        location
    );
    "global"
}

pub fn is_multi_region(location: &str) -> bool {
    matches!(location, "us" | "eu")
}

#[cfg(test)]
mod vertex_defaults_registry_tests {
    use crate::core::{ModelFields, ModelStore, Route};
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[tokio::test]
    async fn custom_gemini_alias_route_uses_vertex_defaults_for_char_budget() {
        let (pool, db_name) = setup_test_db().await;
        let alias = ModelFields {
            label: "Custom Gemini".to_string(),
            routes: vec![Route {
                provider: "vertex".to_string(),
                id: Some("gemini-4-carbon".to_string()),
                context_window: Some(1_048_576),
            }],
            preferred_provider: None,
            vision: false,
            sort_order: 78,
        };
        let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
        ModelStore::create(&pool, &bus, "custom-gemini", &alias, None)
            .await
            .unwrap();
        let registry = crate::llm::model_registry::empty();
        crate::llm::model_registry::reload(&registry, &pool).await;
        let route =
            crate::llm::model_registry::resolve_route(&registry, "custom-gemini", None, |_| true)
                .unwrap();
        let defaults = super::sdk_request_defaults(&route.wire_id, Some("medium"));
        let cap = defaults["body"]["generationConfig"]["maxOutputTokens"]
            .as_u64()
            .unwrap() as usize;
        let window = route.context_window.unwrap();
        assert_eq!(
            crate::llm::context_tokens::agent_context_char_budget_for(&route.wire_id, window),
            (window - cap) * 3 / 2
        );
        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}

use async_trait::async_trait;
use base64::Engine as _;
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;

use crate::llm::vertex::{LocationHandle, TokenCache};

pub use super::provider_factory::{ImageProvider, ImageResult, ImageSize};

pub struct OpenAiImageProvider {
    api_key: String,
    model: String,
    name: String,
    client: reqwest::Client,
}

impl OpenAiImageProvider {
    pub fn new(
        api_key: String,
        model: String,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let name = format!("OpenAI {}", model);
        Ok(Self {
            api_key,
            model,
            name,
            client: reqwest::Client::builder()
                .use_rustls_tls()
                .timeout(Duration::from_secs(120))
                .build()?,
        })
    }

    fn openai_size(size: ImageSize) -> &'static str {
        match size {
            ImageSize::Square => "1024x1024",
            ImageSize::Landscape => "1536x1024",
            ImageSize::Portrait => "1024x1536",
            ImageSize::Auto => "auto",
        }
    }

    async fn read_image_response(
        &self,
        resp: reqwest::Response,
        call: &str,
    ) -> Result<ImageResult, Box<dyn std::error::Error + Send + Sync>> {
        let error_headers = resp.headers().clone();
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            if let Some(cap) = crate::llm::metered::http_spend_cap(
                crate::llm::ProviderKind::OpenAi,
                status.as_u16(),
                &error_headers,
                &text,
            )
            .await
            {
                return Err(cap.into());
            }
            return Err(crate::llm::ProviderError::from_http(
                "OpenAI image",
                status.as_u16(),
                &text,
            )
            .into());
        }

        let response: OpenAiImageResponse = resp.json().await?;
        let b64 = response
            .data
            .first()
            .and_then(|d| d.b64_json.as_ref())
            .ok_or_else(|| format!("No image data in OpenAI {call} response"))?;

        let bytes = base64::engine::general_purpose::STANDARD.decode(b64)?;
        let (input_tokens, output_tokens) = usage_tokens(&response.usage);
        Ok(ImageResult {
            bytes,
            mime_type: "image/png".to_string(),
            input_tokens,
            output_tokens,
            model: self.model.clone(),
        })
    }
}

#[derive(Deserialize)]
struct OpenAiImageResponse {
    data: Vec<OpenAiImageData>,
    #[serde(default)]
    usage: Option<OpenAiImageUsage>,
}

#[derive(Deserialize)]
struct OpenAiImageData {
    b64_json: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiImageUsage {
    #[serde(default)]
    input_tokens: Option<u32>,
    #[serde(default)]
    output_tokens: Option<u32>,
}

fn usage_tokens(usage: &Option<OpenAiImageUsage>) -> (Option<u32>, Option<u32>) {
    match usage {
        Some(u) => (u.input_tokens, u.output_tokens),
        None => (None, None),
    }
}

fn openai_edit_image_type(bytes: &[u8], index: usize) -> Result<(&'static str, String), String> {
    use crate::core::blobs::{ext_for_mime, sniff_image_mime};
    let mime = sniff_image_mime(bytes)
        .filter(|mime| matches!(*mime, "image/png" | "image/jpeg" | "image/webp"))
        .ok_or_else(|| {
            format!(
                "OpenAI image edit input {} must be PNG, JPEG, or WebP",
                index + 1
            )
        })?;
    let ext = ext_for_mime(mime).ok_or_else(|| format!("No filename extension for {mime}"))?;
    Ok((mime, format!("image_{index}.{ext}")))
}

#[async_trait]
impl ImageProvider for OpenAiImageProvider {
    async fn generate(
        &self,
        prompt: &str,
        input_images: Vec<Vec<u8>>,
        size: ImageSize,
        _call: crate::llm::metered::CallToken,
    ) -> Result<ImageResult, Box<dyn std::error::Error + Send + Sync>> {
        let provider = crate::llm::ProviderKind::OpenAi;
        crate::llm::call_trace::routed_to(provider);
        crate::llm::metered::check_provider(provider).await?;
        let size_str = Self::openai_size(size);

        let (call, resp) = if input_images.is_empty() {
            let body = serde_json::json!({
                "model": self.model,
                "prompt": prompt,
                "n": 1,
                "size": size_str,
                "output_format": "png",
            });

            let resp = self
                .client
                .post("https://api.openai.com/v1/images/generations")
                .header("Authorization", format!("Bearer {}", self.api_key))
                .header("Content-Type", "application/json")
                .json(&body)
                .send()
                .await?;
            ("generation", resp)
        } else {
            let mut form = reqwest::multipart::Form::new()
                .text("model", self.model.clone())
                .text("prompt", prompt.to_string())
                .text("n", "1")
                .text("size", size_str.to_string());

            for (i, img_bytes) in input_images.into_iter().enumerate() {
                let (mime, filename) = openai_edit_image_type(&img_bytes, i)?;
                let part = reqwest::multipart::Part::bytes(img_bytes)
                    .file_name(filename)
                    .mime_str(mime)?;
                form = form.part("image[]".to_string(), part);
            }

            let resp = self
                .client
                .post("https://api.openai.com/v1/images/edits")
                .header("Authorization", format!("Bearer {}", self.api_key))
                .multipart(form)
                .send()
                .await?;
            ("edit", resp)
        };

        self.read_image_response(resp, call).await
    }

    fn supports_multi_image(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        &self.name
    }
}

pub struct VertexImagenProvider {
    project_id: String,
    location: LocationHandle,
    token_cache: TokenCache,
    client: reqwest::Client,
}

impl VertexImagenProvider {
    pub fn with_location_handle(
        project_id: String,
        location: LocationHandle,
        token_cache: TokenCache,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Self {
            project_id,
            location,
            token_cache,
            client: reqwest::Client::builder()
                .use_rustls_tls()
                .timeout(Duration::from_secs(120))
                .build()?,
        })
    }

    fn current_location(&self) -> String {
        crate::llm::vertex::read_location(&self.location)
    }

    async fn get_access_token(&self) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        crate::llm::vertex::get_cached_access_token(&self.token_cache).await
    }

    fn imagen_aspect_ratio(size: ImageSize) -> &'static str {
        match size {
            ImageSize::Square => "1:1",
            ImageSize::Landscape => "16:9",
            ImageSize::Portrait => "9:16",
            ImageSize::Auto => "1:1",
        }
    }
}

#[async_trait]
impl ImageProvider for VertexImagenProvider {
    async fn generate(
        &self,
        prompt: &str,
        input_images: Vec<Vec<u8>>,
        size: ImageSize,
        _call: crate::llm::metered::CallToken,
    ) -> Result<ImageResult, Box<dyn std::error::Error + Send + Sync>> {
        let provider = crate::llm::ProviderKind::Vertex;
        crate::llm::call_trace::routed_to(provider);
        crate::llm::metered::check_provider(provider).await?;
        let token = self.get_access_token().await?;
        let aspect_ratio = Self::imagen_aspect_ratio(size);
        let location = self.current_location();

        let (model, url, body) = if input_images.is_empty() {
            let url = format!(
                "https://{}/v1/projects/{}/locations/{}/publishers/google/models/imagen-4.0-generate-001:predict",
                crate::llm::vertex::vertex_host(&location), self.project_id, location
            );
            let body = serde_json::json!({
                "instances": [{"prompt": prompt}],
                "parameters": {
                    "sampleCount": 1,
                    "aspectRatio": aspect_ratio,
                    "outputOptions": {"mimeType": "image/png"}
                }
            });
            ("imagen-4.0-generate-001", url, body)
        } else {
            // INVARIANT: Image editing uses imagen-3.0-capability-001 with REFERENCE_TYPE_RAW
            // (instruct customization). imagen-4.0-generate-001 does not support referenceImages.
            let img_b64 = base64::engine::general_purpose::STANDARD.encode(&input_images[0]);
            let url = format!(
                "https://{}/v1/projects/{}/locations/{}/publishers/google/models/imagen-3.0-capability-001:predict",
                crate::llm::vertex::vertex_host(&location), self.project_id, location
            );
            let body = serde_json::json!({
                "instances": [{
                    "prompt": prompt,
                    "referenceImages": [{
                        "referenceId": 1,
                        "referenceType": "REFERENCE_TYPE_RAW",
                        "referenceImage": {
                            "bytesBase64Encoded": img_b64
                        }
                    }]
                }],
                "parameters": {
                    "sampleCount": 1,
                    "aspectRatio": aspect_ratio,
                    "outputOptions": {"mimeType": "image/png"}
                }
            });
            ("imagen-3.0-capability-001", url, body)
        };

        let resp = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await?;

        let error_headers = resp.headers().clone();
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            if let Some(cap) = crate::llm::metered::http_spend_cap(
                crate::llm::ProviderKind::Vertex,
                status.as_u16(),
                &error_headers,
                &text,
            )
            .await
            {
                return Err(cap.into());
            }
            return Err(
                crate::llm::ProviderError::from_http("Imagen", status.as_u16(), &text).into(),
            );
        }

        let response: serde_json::Value = resp.json().await?;
        let b64 = response["predictions"][0]["bytesBase64Encoded"]
            .as_str()
            .ok_or("No image data in Imagen response")?;

        let bytes = base64::engine::general_purpose::STANDARD.decode(b64)?;
        Ok(ImageResult {
            bytes,
            mime_type: "image/png".to_string(),
            input_tokens: None,
            output_tokens: None,
            model: model.to_string(),
        })
    }

    fn supports_multi_image(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "Vertex AI Imagen 4"
    }
}

/// INVARIANT: Resolve the configured image provider from the live `image_model`
/// preference. Constructed fresh per call so Settings changes take effect
/// without an engine restart; cost is dwarfed by the image-API roundtrip.
pub async fn build_image_provider(
    pool: &sqlx::PgPool,
    openai_api_key: Option<&str>,
    vertex_project_id: &str,
    vertex_location: &LocationHandle,
    vertex_token_cache: &Option<TokenCache>,
) -> Option<Arc<dyn ImageProvider>> {
    let model = crate::core::prefs::IMAGE_MODEL.read(pool).await;
    let model = model.as_str();

    let build_imagen = || -> Option<Arc<dyn ImageProvider>> {
        let tc = vertex_token_cache
            .clone()
            .unwrap_or_else(|| Arc::new(std::sync::Mutex::new(None)));
        match VertexImagenProvider::with_location_handle(
            vertex_project_id.to_string(),
            vertex_location.clone(),
            tc,
        ) {
            Ok(p) => Some(Arc::new(p)),
            Err(e) => {
                crate::log_legacy!("[Image] Failed to build Vertex Imagen HTTP client: {}", e);
                None
            }
        }
    };
    let build_openai = |key: &str, model: &str| -> Option<Arc<dyn ImageProvider>> {
        match OpenAiImageProvider::new(key.to_string(), model.to_string()) {
            Ok(p) => Some(Arc::new(p)),
            Err(e) => {
                crate::log_legacy!(
                    "[Image] Failed to build OpenAI {} HTTP client: {}",
                    model,
                    e
                );
                None
            }
        }
    };

    match model {
        openai if openai.starts_with("gpt-image-") => match openai_api_key {
            Some(key) => {
                crate::log_legacy!("[Image] Using OpenAI {}", model);
                build_openai(key, model)
            }
            None => {
                crate::log_legacy!(
                    concat!(
                        "[Image] {} selected but no OpenAI key is configured (",
                        providers_settings!(),
                        " or OPENAI_API_KEY)"
                    ),
                    model
                );
                None
            }
        },
        "imagen-4" => {
            if vertex_project_id.is_empty() {
                crate::log_legacy!(
                    "[Image] imagen-4 selected but no Google Cloud project is configured (set VERTEX_PROJECT_ID or run `gcloud auth application-default login`)"
                );
                return None;
            }
            crate::log_legacy!("[Image] Using Vertex AI Imagen 4");
            build_imagen()
        }
        _ => {
            if !vertex_project_id.is_empty() {
                crate::log_legacy!("[Image] Auto-selected Vertex AI Imagen 4");
                build_imagen()
            } else if let Some(key) = openai_api_key {
                let openai = crate::core::preference_catalog::OPENAI_IMAGE_MODEL;
                crate::log_legacy!("[Image] Auto-selected OpenAI {}", openai);
                build_openai(key, openai)
            } else {
                crate::log_legacy!(
                    "[Image] No image provider available (no Vertex or OpenAI credentials)"
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn openai_edit_image_names_parts_by_their_bytes() {
        use base64::Engine as _;
        let png = base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==").unwrap();
        assert_eq!(
            super::openai_edit_image_type(&png, 0).unwrap(),
            ("image/png", "image_0.png".to_string())
        );
        assert_eq!(
            super::openai_edit_image_type(b"\xff\xd8\xff\xe0", 1).unwrap(),
            ("image/jpeg", "image_1.jpg".to_string())
        );
        assert!(super::openai_edit_image_type(b"GIF89a", 2).is_err());
        assert!(super::openai_edit_image_type(b"not an image", 3).is_err());
    }

    #[tokio::test]
    async fn image_billing_refusals_name_openai() {
        let app = axum::Router::new()
            .fallback(|| async { (axum::http::StatusCode::PAYMENT_REQUIRED, "Payment required") });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let response = reqwest::get(format!("http://{address}")).await.unwrap();
        let provider = super::OpenAiImageProvider::new("key".into(), "image-model".into()).unwrap();
        let error = provider
            .read_image_response(response, "generation")
            .await
            .err()
            .unwrap();
        let cap = error
            .downcast_ref::<crate::llm::spend_cap::SpendCapReached>()
            .unwrap();
        assert_eq!(cap.provider, crate::llm::ProviderKind::OpenAi);
        server.abort();
    }

    use super::*;

    #[test]
    fn image_size_parse_size_parses_known_values() {
        assert!(matches!(ImageSize::parse_size("square"), ImageSize::Square));
        assert!(matches!(
            ImageSize::parse_size("landscape"),
            ImageSize::Landscape
        ));
        assert!(matches!(
            ImageSize::parse_size("portrait"),
            ImageSize::Portrait
        ));
        assert!(matches!(ImageSize::parse_size("auto"), ImageSize::Auto));
        assert!(matches!(ImageSize::parse_size("unknown"), ImageSize::Auto));
    }

    #[test]
    fn openai_size_mapping() {
        assert_eq!(
            OpenAiImageProvider::openai_size(ImageSize::Square),
            "1024x1024"
        );
        assert_eq!(
            OpenAiImageProvider::openai_size(ImageSize::Landscape),
            "1536x1024"
        );
        assert_eq!(
            OpenAiImageProvider::openai_size(ImageSize::Portrait),
            "1024x1536"
        );
        assert_eq!(OpenAiImageProvider::openai_size(ImageSize::Auto), "auto");
    }

    #[test]
    fn image_provider_constructors_return_result() {
        type BoxErr = Box<dyn std::error::Error + Send + Sync>;
        let openai: Result<OpenAiImageProvider, BoxErr> =
            OpenAiImageProvider::new("sk-test".into(), "gpt-image-2".into());
        assert!(openai.is_ok());

        let token_cache: TokenCache = Arc::new(std::sync::Mutex::new(None));
        let location = crate::llm::vertex::location_handle("us-central1".into());
        let vertex: Result<VertexImagenProvider, BoxErr> =
            VertexImagenProvider::with_location_handle(
                "test-project".into(),
                location,
                token_cache,
            );
        assert!(vertex.is_ok());
    }

    #[test]
    fn imagen_aspect_ratio_mapping() {
        assert_eq!(
            VertexImagenProvider::imagen_aspect_ratio(ImageSize::Square),
            "1:1"
        );
        assert_eq!(
            VertexImagenProvider::imagen_aspect_ratio(ImageSize::Landscape),
            "16:9"
        );
        assert_eq!(
            VertexImagenProvider::imagen_aspect_ratio(ImageSize::Portrait),
            "9:16"
        );
    }

    #[tokio::test]
    async fn build_image_provider_reads_current_preference_each_call() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let location = crate::llm::vertex::location_handle("us-central1".into());
        let token_cache: Option<TokenCache> = Some(Arc::new(std::sync::Mutex::new(None)));
        let project_id = "test-project";
        let api_key = Some("sk-test");

        crate::test_support::seed_preference(
            &pool,
            crate::core::prefs::IMAGE_MODEL.key(),
            "imagen-4",
        )
        .await
        .unwrap();
        let p1 = build_image_provider(&pool, api_key, project_id, &location, &token_cache).await;
        assert_eq!(
            p1.expect("provider should be built").name(),
            "Vertex AI Imagen 4"
        );

        crate::test_support::seed_preference(
            &pool,
            crate::core::prefs::IMAGE_MODEL.key(),
            "gpt-image-2",
        )
        .await
        .unwrap();
        let p2 = build_image_provider(&pool, api_key, project_id, &location, &token_cache).await;
        assert_eq!(
            p2.expect("provider should be built").name(),
            "OpenAI gpt-image-2"
        );

        pool.close().await;
        crate::test_support::teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn build_image_provider_auto_mode_prefers_vertex() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let location = crate::llm::vertex::location_handle("us-central1".into());
        let token_cache: Option<TokenCache> = Some(Arc::new(std::sync::Mutex::new(None)));

        let p1 = build_image_provider(
            &pool,
            Some("sk-test"),
            "test-project",
            &location,
            &token_cache,
        )
        .await;
        assert_eq!(
            p1.expect("provider should be built").name(),
            "Vertex AI Imagen 4"
        );

        let p2 = build_image_provider(&pool, Some("sk-test"), "", &location, &token_cache).await;
        assert_eq!(
            p2.expect("provider should be built").name(),
            "OpenAI gpt-image-2.5-flare"
        );

        let p3 = build_image_provider(&pool, None, "", &location, &token_cache).await;
        assert!(p3.is_none(), "no credentials → no provider");

        pool.close().await;
        crate::test_support::teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn every_offered_openai_model_builds_under_its_own_id() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let location = crate::llm::vertex::location_handle("us-central1".into());
        let token_cache: Option<TokenCache> = Some(Arc::new(std::sync::Mutex::new(None)));
        let crate::core::preference_catalog::PrefValue::Enum(offered) =
            crate::core::prefs::IMAGE_MODEL.spec.value
        else {
            panic!("image_model is an enum");
        };

        let openai: Vec<&str> = offered
            .iter()
            .copied()
            .filter(|id| id.starts_with("gpt-image-"))
            .collect();
        assert!(openai.len() >= 2, "the picker offers {:?}", offered);
        for id in openai {
            crate::test_support::seed_preference(&pool, crate::core::prefs::IMAGE_MODEL.key(), id)
                .await
                .unwrap();
            let provider = build_image_provider(
                &pool,
                Some("sk-test"),
                "test-project",
                &location,
                &token_cache,
            )
            .await;
            assert_eq!(
                provider.expect("provider should be built").name(),
                format!("OpenAI {id}")
            );
        }

        pool.close().await;
        crate::test_support::teardown_test_db(&db_name).await;
    }
}

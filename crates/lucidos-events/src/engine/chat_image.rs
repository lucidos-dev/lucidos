use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatImage {
    pub base64: String,
    #[serde(default)]
    pub mime_type: String,
}

pub const MAX_IMAGE_BASE64_BYTES: usize = 4_500_000;

pub const MAX_IMAGE_DIMENSION: u32 = 2048;

pub const LLM_SUPPORTED_IMAGE_MIMES: &[&str] =
    &["image/jpeg", "image/png", "image/gif", "image/webp"];

pub fn is_llm_supported_image_mime(mime: &str) -> bool {
    LLM_SUPPORTED_IMAGE_MIMES.contains(&mime)
}

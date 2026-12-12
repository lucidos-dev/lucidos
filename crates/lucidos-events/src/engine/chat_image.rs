use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatImage {
    pub base64: String,
    #[serde(default)]
    pub mime_type: String,
}

pub const MAX_IMAGE_BASE64_BYTES: usize = 4_500_000;

pub const MAX_IMAGE_DIMENSION: u32 = 2048;

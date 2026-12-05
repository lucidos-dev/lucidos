use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatImage {
    pub base64: String,
    #[serde(default)]
    pub mime_type: String,
}

pub const MAX_IMAGE_BASE64_BYTES: usize = 4_500_000;

pub const MAX_IMAGE_DIMENSION: u32 = 2048;

const PROVIDER_MAX_IMAGE_SIDE: u32 = 8000;

impl ChatImage {
    pub fn compress(self) -> Self {
        use base64::Engine as _;
        use image::GenericImageView;

        let raw = match base64::engine::general_purpose::STANDARD.decode(&self.base64) {
            Ok(bytes) => bytes,
            Err(e) => {
                crate::log_legacy!("[Image] base64 decode failed, skipping compression: {}", e);
                return self;
            }
        };

        let img = match image::load_from_memory(&raw) {
            Ok(img) => img,
            Err(e) => {
                crate::log_legacy!("[Image] image decode failed, skipping compression: {}", e);
                return self;
            }
        };

        let img = crate::core::blobs::apply_exif_orientation(&raw, img);

        let (orig_w, orig_h) = img.dimensions();
        let orig_base64_len = self.base64.len();

        let img = if orig_w > MAX_IMAGE_DIMENSION || orig_h > MAX_IMAGE_DIMENSION {
            img.resize(
                MAX_IMAGE_DIMENSION,
                MAX_IMAGE_DIMENSION,
                image::imageops::FilterType::Lanczos3,
            )
        } else {
            img
        };

        let (new_w, new_h) = img.dimensions();

        let mut jpeg_buf = std::io::Cursor::new(Vec::new());
        if let Err(e) = img.write_to(&mut jpeg_buf, image::ImageFormat::Jpeg) {
            crate::log_legacy!("[Image] JPEG encoding failed: {}", e);
            return self;
        }

        let mut jpeg_bytes = jpeg_buf.into_inner();
        let mut encoded = base64::engine::general_purpose::STANDARD.encode(&jpeg_bytes);

        let mut scale: f64 = 0.8;
        while encoded.len() > MAX_IMAGE_BASE64_BYTES && scale > 0.1 {
            let sw = ((new_w as f64) * scale).max(1.0) as u32;
            let sh = ((new_h as f64) * scale).max(1.0) as u32;
            let resized = img.resize(sw, sh, image::imageops::FilterType::Lanczos3);
            let mut buf = std::io::Cursor::new(Vec::new());
            if resized.write_to(&mut buf, image::ImageFormat::Jpeg).is_ok() {
                jpeg_bytes = buf.into_inner();
                encoded = base64::engine::general_purpose::STANDARD.encode(&jpeg_bytes);
            }
            scale *= 0.7;
        }

        crate::log_legacy!(
            "[Image] {}x{} ({} KB) → {}x{} ({} KB)",
            orig_w,
            orig_h,
            orig_base64_len / 1024,
            new_w,
            new_h,
            encoded.len() / 1024
        );

        ChatImage {
            base64: encoded,
            mime_type: "image/jpeg".to_string(),
        }
    }

    /// INVARIANT: Fit this image to what a model accepts. It runs [`compress`] when the
    /// base64 payload is over `MAX_IMAGE_BASE64_BYTES` or either side is over
    /// `PROVIDER_MAX_IMAGE_SIDE`. Otherwise it returns the image untouched, in
    /// its original format, with no quality loss.
    ///
    /// This is the single decision point for "can this image go to a model".
    /// Every LLM-bound image path routes through it: chat message blocks, the
    /// image-description pass, `read_file` and `view_image`. A full-page
    /// screenshot is often under the byte limit but over the side limit.
    ///
    /// [`compress`]: ChatImage::compress
    pub fn fit_for_llm(self) -> Self {
        if self.base64.len() > MAX_IMAGE_BASE64_BYTES || self.exceeds_provider_max_side() {
            self.compress()
        } else {
            self
        }
    }

    fn exceeds_provider_max_side(&self) -> bool {
        use base64::Engine as _;

        let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&self.base64) else {
            return false;
        };
        image::ImageReader::new(std::io::Cursor::new(raw))
            .with_guessed_format()
            .ok()
            .and_then(|reader| reader.into_dimensions().ok())
            .is_some_and(|(w, h)| w.max(h) > PROVIDER_MAX_IMAGE_SIDE)
    }
}

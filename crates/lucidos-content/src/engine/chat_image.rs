use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{codecs::jpeg::JpegEncoder, DynamicImage};
use lucidos_events::engine::chat_image::is_llm_supported_image_mime;

use crate::core::blobs::decode_image_with_orientation;

pub use lucidos_events::engine::chat_image::{
    ChatImage, MAX_IMAGE_BASE64_BYTES, MAX_IMAGE_DIMENSION,
};

const PROVIDER_MAX_IMAGE_SIDE: u32 = 8000;

pub trait ChatImageExt {
    fn try_fit_for_llm(self) -> Result<Self, String>
    where
        Self: Sized;
}

impl ChatImageExt for ChatImage {
    fn try_fit_for_llm(mut self) -> Result<Self, String> {
        let (mime, image) = decode(&self)?;
        if is_llm_supported_image_mime(mime)
            && self.base64.len() <= MAX_IMAGE_BASE64_BYTES
            && image.width().max(image.height()) <= PROVIDER_MAX_IMAGE_SIDE
        {
            if self.mime_type != mime {
                self.mime_type = mime.to_owned();
            }
            return Ok(self);
        }
        encode_jpeg_under_limit(&image, MAX_IMAGE_BASE64_BYTES)
    }
}

fn decode(image: &ChatImage) -> Result<(&'static str, std::sync::Arc<DynamicImage>), String> {
    let bytes = STANDARD
        .decode(&image.base64)
        .map_err(|_| "Invalid base64 in image".to_string())?;
    decode_image_with_orientation(&bytes).map_err(|error| error.to_string())
}

pub fn encode_jpeg_under_limit(
    image: &DynamicImage,
    max_base64_bytes: usize,
) -> Result<ChatImage, String> {
    let mut rgb = if image.width().max(image.height()) > MAX_IMAGE_DIMENSION {
        image
            .thumbnail(MAX_IMAGE_DIMENSION, MAX_IMAGE_DIMENSION)
            .to_rgb8()
    } else {
        image.to_rgb8()
    };
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        JpegEncoder::new(&mut bytes)
            .encode_image(&rgb)
            .map_err(|error| format!("Could not encode image as JPEG: {error}"))?;
        if bytes.len().div_ceil(3) * 4 <= max_base64_bytes {
            return Ok(ChatImage {
                base64: STANDARD.encode(bytes),
                mime_type: "image/jpeg".into(),
            });
        }
        if rgb.width().max(rgb.height()) <= 1 {
            return Err("Could not fit image under the provider's byte limit".into());
        }
        rgb = image::imageops::thumbnail(
            &rgb,
            (rgb.width() * 3 / 4).max(1),
            (rgb.height() * 3 / 4).max(1),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageFormat;
    use std::io::Cursor;

    fn encoded_image(format: ImageFormat, width: u32, height: u32) -> ChatImage {
        let pixels = DynamicImage::new_rgba8(width, height);
        let mut buffer = Cursor::new(Vec::new());
        if format == ImageFormat::Jpeg {
            pixels.to_rgb8().write_to(&mut buffer, format).unwrap();
        } else {
            pixels.write_to(&mut buffer, format).unwrap();
        }
        ChatImage {
            base64: STANDARD.encode(buffer.into_inner()),
            mime_type: format.to_mime_type().into(),
        }
    }

    #[test]
    fn llm_formats_pass_through_byte_identically_and_mislabelling_is_corrected() {
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
        ] {
            let mut image = encoded_image(format, 4, 2);
            image.mime_type = "unknown".into();
            let fitted = image.clone().try_fit_for_llm().unwrap();
            assert_eq!(fitted.mime_type, format.to_mime_type());
            assert_eq!(fitted.base64, image.base64);
        }
    }

    #[test]
    fn llm_fit_converts_nonportable_rgba_and_oversized_images() {
        for (format, width) in [
            (ImageFormat::Tiff, 4),
            (ImageFormat::Bmp, 4),
            (ImageFormat::Ico, 4),
            (ImageFormat::Png, PROVIDER_MAX_IMAGE_SIDE + 1),
        ] {
            let fitted = encoded_image(format, width, 2).try_fit_for_llm().unwrap();
            assert_eq!(fitted.mime_type, "image/jpeg");
            assert!(fitted.base64.len() <= MAX_IMAGE_BASE64_BYTES);
            let decoded =
                image::load_from_memory(&STANDARD.decode(fitted.base64).unwrap()).unwrap();
            assert!(decoded.width().max(decoded.height()) <= PROVIDER_MAX_IMAGE_SIDE);
        }
    }

    #[test]
    fn llm_fit_never_returns_invalid_or_unsupported_bytes() {
        for base64 in ["?", "AAAA", "iVBORw0KGgo=", "JVBERi0xLjc="] {
            assert!(ChatImage {
                base64: base64.into(),
                mime_type: "image/png".into()
            }
            .try_fit_for_llm()
            .is_err());
        }
    }
}

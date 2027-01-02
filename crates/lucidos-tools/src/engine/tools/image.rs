use super::super::LucidosEngine;
use crate::core::WriteAnnouncement;
use crate::engine::types::ChatImage;
use crate::llm::ImageSize;
use crate::runtime::agent_sandbox::FileAccessCheck;
use base64::Engine as _;

fn looks_like_description_prompt(prompt: &str) -> bool {
    const PREFIXES: &[&[u8]] = &[
        b"describe ",
        b"analyse ",
        b"analyze ",
        b"summarize ",
        b"summarise ",
        b"transcribe ",
        b"explain ",
        b"identify ",
        b"read the ",
        b"what is in ",
        b"what's in ",
        b"what does this ",
        b"what do you see ",
        b"tell me about this image",
        b"tell me what ",
    ];
    let trimmed = prompt.trim_start().as_bytes();
    PREFIXES.iter().any(|needle| {
        trimmed.len() >= needle.len() && trimmed[..needle.len()].eq_ignore_ascii_case(needle)
    })
}

pub(crate) use crate::engine::ports::tools::{is_thread_image_ref, resolve_thread_image_refs};

#[easy_ext::ext(ImageExt)]
pub(crate) impl LucidosEngine {
    async fn current_image_provider(
        &self,
    ) -> Option<std::sync::Arc<dyn crate::llm::ImageProvider>> {
        self.workspace_providers
            .build_image(
                &self.pool,
                self.openai_api_key.as_deref(),
                &self.vertex_project_id,
                &self.vertex_location,
                &self.vertex_token_cache,
            )
            .await
    }

    async fn execute_generate_image(
        &self,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let provider = self.current_image_provider().await.ok_or(concat!(
            "No image provider configured. Add an OpenAI key under ",
            providers_settings!(),
            " (or set OPENAI_API_KEY), or configure Google Cloud (set \
                 VERTEX_PROJECT_ID or run `gcloud auth application-default login`).",
        ))?;

        let prompt = args
            .get("prompt")
            .and_then(|v| v.as_str())
            .ok_or("prompt is required")?;

        // Guard against tool misuse: the model sometimes calls generate_image
        // with prompts like "describe this image in detail" expecting back a
        // text description. The provider would then synthesise a derivative
        // image of nothing useful. Block these prompts with a pointer at the
        // model's native vision instead.
        // TEMPORARY MEASURE — model-tolerance (removable; see
        // docs/temporary-measures.md § "generate_image vision-misuse guard",
        // governed by .claude/rules/temporary-measures.md). Drop once the model
        // reliably stops mistaking generate_image for a vision tool.
        if looks_like_description_prompt(prompt) {
            return Err(
                "this prompt looks like a request to describe/analyse an image, but \
                 `generate_image` SYNTHESISES new images and returns image bytes — not \
                 text descriptions. To describe or analyse an image, just describe it \
                 directly in your reply: you have native vision over recent images in the \
                 conversation. If the image was posted earlier and you can no longer see \
                 it, call view_image with its 'img-<hex>' handle first to bring it back \
                 into view, then describe it."
                    .into(),
            );
        }

        let size = args
            .get("size")
            .and_then(|v| v.as_str())
            .map(ImageSize::parse_size)
            .unwrap_or(ImageSize::Auto);

        let raw_save_path = args
            .get("save_as_artifact")
            .and_then(|v| v.as_str())
            .filter(|path| !path.trim().is_empty());
        // INVARIANT: Refused before the provider call, which the user pays for. Refused
        // after it, the image is generated, billed and then thrown away.
        if let Some(path) = raw_save_path {
            self.artifact_manager
                .check_target(crate::core::artifact_relative_path(path))
                .map_err(|error| format!("Invalid save_as_artifact path '{path}': {error}"))?;
        }
        let save_as_artifact = raw_save_path.map(crate::core::artifact_relative_path);

        let input_refs: Vec<String> = args
            .get("input_images")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        if input_refs.len() > 1 && !provider.supports_multi_image() {
            return Err(format!(
                "the current image provider ({}) only supports one input image for editing. \
                 You provided {} images. Please ask the user which image they'd like to use, \
                 or switch to a provider that supports multiple images.",
                provider.name(),
                input_refs.len()
            )
            .into());
        }

        let mut input_images: Vec<Vec<u8>> = Vec::new();
        for reference in &input_refs {
            let bytes = self
                .resolve_image_reference(reference, thread_id)
                .await
                .map_err(|error| format!("Could not resolve input image '{reference}': {error}"))?;
            let fitted = tokio::task::spawn_blocking(move || fit_edit_image(bytes))
                .await?
                .map_err(|error| format!("Could not prepare input image '{reference}': {error}"))?;
            input_images.push(fitted);
        }

        crate::log_legacy!(
            "[Image] Generating with {} (prompt: {}, inputs: {}, size: {:?})",
            provider.name(),
            &prompt[..prompt.floor_char_boundary(50)],
            input_images.len(),
            size
        );

        let result = crate::engine::AuxCapture::new(
            &self.event_bus,
            thread_id,
            crate::engine::ContextPurpose::ImageGen,
        )
        .generate(provider.as_ref(), prompt, input_images, size)
        .await?;

        // Generated images are stored inline in ToolResult; that wire format is JPEG.
        let artifact_ext = save_as_artifact
            .and_then(|path| std::path::Path::new(path).extension())
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase);
        let (artifact_bytes, fitted) = tokio::task::spawn_blocking(move || {
            prepare_generated_image(result.bytes, artifact_ext.as_deref())
        })
        .await?
        .map_err(|error| format!("The generated image could not be read: {error}"))?;

        let result_text = match save_as_artifact {
            None => "Image generated successfully.".to_string(),
            Some(path) => match self
                .save_generated_image(path, &artifact_bytes, thread_id)
                .await
            {
                Ok(not_kept) => {
                    crate::log_legacy!("[Image] Saved to artifact: {}", path);
                    not_kept.note_after(format!("Image generated and saved to artifacts/{path}."))
                }
                Err(error) => {
                    crate::log_legacy!("[Image] Could not save to artifact {}: {}", path, error);
                    format!("Image generated, but not saved to artifacts/{path}: {error}")
                }
            },
        };

        Ok(generated_image_result(&fitted.base64, &result_text))
    }

    async fn save_generated_image(
        &self,
        artifact_path: &str,
        bytes: &[u8],
        thread_id: uuid::Uuid,
    ) -> Result<crate::core::keep_before_change::NotKept, Box<dyn std::error::Error + Send + Sync>>
    {
        let saved = self
            .artifact_manager
            .write_and_commit(
                &self.lock_workspace_repo().await,
                &self.event_bus,
                artifact_path,
                bytes,
                &format!("feat: generated image {artifact_path}"),
                WriteAnnouncement::Entity {
                    writer: crate::core::artifact_writer::ArtifactWriterOrigin::Thread(thread_id),
                    source: Some("generate_image".to_string()),
                    writer_thread_id: Some(thread_id),
                },
            )
            .await?;
        Ok(saved.not_kept)
    }

    async fn execute_save_thread_image(
        &self,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let reference = args
            .get("image")
            .and_then(|v| v.as_str())
            .ok_or("image is required (an 'img-<hex>' handle, or 'thread:1')")?;

        if !is_thread_image_ref(reference) {
            return Err(
                "image must name an image already in this thread: its 'img-<hex>' \
                 handle, or 'thread:1'"
                    .into(),
            );
        }

        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or("path is required, under artifacts/ (e.g. 'artifacts/reports/photo.jpg')")?;

        if crate::core::is_path_traversal(path) {
            return Err("Invalid path (must not contain '..' or start with '/' or '\\')".into());
        }
        let artifact_path = crate::core::artifact_relative_path(path);

        let raw_bytes = self.resolve_image_reference(reference, thread_id).await?;

        let saved = self
            .artifact_manager
            .write_and_commit(
                &self.lock_workspace_repo().await,
                &self.event_bus,
                artifact_path,
                &raw_bytes,
                &format!("feat: save thread image to {}", artifact_path),
                WriteAnnouncement::Entity {
                    writer: crate::core::artifact_writer::ArtifactWriterOrigin::Thread(thread_id),
                    source: Some("save_thread_image".to_string()),
                    writer_thread_id: Some(thread_id),
                },
            )
            .await?;

        crate::log_legacy!("[Image] Saved thread image to artifact: {}", artifact_path);

        let reply = format!("Image saved to artifacts/{}.", artifact_path);
        Ok(saved.not_kept.note_after(reply))
    }

    /// INVARIANT: Re-load an image posted earlier in the thread back into the model's
    /// vision. Takes an `img-<hex>` handle or a `thread:N` reference, and
    /// returns the `[IMAGE_CONTENT:<type>]\n<base64>` sentinel. The agentic
    /// loop (`parse_image_content_marker`) lifts that into a real
    /// `ContentBlock::Image`, the same path `read_file` uses for image files.
    /// This is the only way the model can see an image that has aged out of
    /// the auto-included window.
    async fn execute_view_image(
        &self,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let reference = args
            .get("image")
            .and_then(|v| v.as_str())
            .ok_or("image is required (an 'img-<hex>' handle, or 'thread:1')")?;

        if !is_thread_image_ref(reference) {
            return Err(
                "image must name an image already in this thread: its 'img-<hex>' \
                 handle, or 'thread:1'. To view an image file saved under \
                 data/artifacts/, use read_file instead."
                    .into(),
            );
        }

        let img = self.resolve_thread_image(reference, thread_id).await?;
        let sentinel = tokio::task::spawn_blocking(move || {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&img.base64)
                .map_err(|error| format!("Invalid base64 in image: {error}"))?;
            crate::engine::tools::files::encode_image_for_read(bytes, &img.mime_type)
        })
        .await?
        .map_err(|error| format!("Could not view image '{reference}': {error}"))?;
        crate::log_legacy!("[Image] view_image loaded {} into vision", reference);
        Ok(sentinel)
    }

    async fn resolve_thread_image(
        &self,
        reference: &str,
        thread_id: uuid::Uuid,
    ) -> Result<ChatImage, Box<dyn std::error::Error + Send + Sync>> {
        let events = self
            .event_store
            .get_thread_events(&thread_id.to_string())
            .await?;
        resolve_thread_image_refs(&self.workspace_path, &events, &[reference.to_string()])?
            .pop()
            .ok_or_else(|| "internal: resolve_thread_image_refs returned no image".into())
    }

    async fn resolve_image_reference(
        &self,
        reference: &str,
        thread_id: uuid::Uuid,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        if is_thread_image_ref(reference) {
            let img = self.resolve_thread_image(reference, thread_id).await?;
            Ok(base64::engine::general_purpose::STANDARD.decode(&img.base64)?)
        } else {
            let (_, full_path) = self.resolve_data_path(reference)?;
            FileAccessCheck::for_workspace(self.workspace_path()).check_pinned_read(&full_path)?;
            if !full_path.real().exists() {
                return Err(format!("Image file not found: {}", reference).into());
            }
            Ok(full_path.read()?)
        }
    }
}

const EDIT_MAX_IMAGE_SIDE: u32 = 8000;

fn fit_edit_image(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    fit_edit_image_to_limit(bytes, crate::engine::types::MAX_IMAGE_BASE64_BYTES)
}

fn fit_edit_image_to_limit(bytes: Vec<u8>, max_base64_bytes: usize) -> Result<Vec<u8>, String> {
    let (mime, decoded) = crate::core::blobs::decode_image_with_orientation(&bytes)
        .map_err(|error| error.to_string())?;
    let within_limits = bytes.len().div_ceil(3) * 4 <= max_base64_bytes
        && decoded.width().max(decoded.height()) <= EDIT_MAX_IMAGE_SIDE;
    // Both image edit providers accept JPEG, PNG, and WebP.
    if matches!(mime, "image/jpeg" | "image/png" | "image/webp") && within_limits {
        return Ok(bytes);
    }
    if has_transparency(&decoded) {
        let max_side = crate::engine::types::MAX_IMAGE_DIMENSION;
        let rgba = if decoded.width().max(decoded.height()) > max_side {
            let ratio = (max_side as f64 / decoded.width() as f64)
                .min(max_side as f64 / decoded.height() as f64);
            let new_w = ((decoded.width() as f64 * ratio).round() as u32).max(1);
            let new_h = ((decoded.height() as f64 * ratio).round() as u32).max(1);
            if let Some(src) = decoded.as_rgba8() {
                resize_rgba_premultiplied(src, new_w, new_h)
            } else {
                resize_rgba_premultiplied(decoded.as_ref(), new_w, new_h)
            }
        } else {
            decoded.to_rgba8()
        };
        return encode_png_under_limit(rgba, max_base64_bytes);
    }
    let fitted = crate::engine::types::encode_jpeg_under_limit(&decoded, max_base64_bytes)?;
    base64::engine::general_purpose::STANDARD
        .decode(fitted.base64)
        .map_err(|error| error.to_string())
}

fn has_transparency(decoded: &image::DynamicImage) -> bool {
    use image::GenericImageView as _;
    if !decoded.color().has_alpha() {
        return false;
    }
    if let Some(rgba) = decoded.as_rgba8() {
        return rgba.pixels().any(|pixel| pixel[3] < 255);
    }
    decoded.pixels().any(|(_, _, pixel)| pixel[3] < 255)
}

fn resize_rgba_premultiplied<I: image::GenericImageView<Pixel = image::Rgba<u8>>>(
    src: &I,
    width: u32,
    height: u32,
) -> image::RgbaImage {
    let (src_w, src_h) = src.dimensions();
    let dst_w = width.max(1);
    let dst_h = height.max(1);
    let mut out = image::RgbaImage::new(dst_w, dst_h);
    if src_w == 0 || src_h == 0 {
        return out;
    }
    for dy in 0..dst_h {
        let y0 = (u64::from(dy) * u64::from(src_h) / u64::from(dst_h)) as u32;
        let y1 = ((u64::from(dy + 1) * u64::from(src_h) / u64::from(dst_h)) as u32)
            .max(y0 + 1)
            .min(src_h);
        for dx in 0..dst_w {
            let x0 = (u64::from(dx) * u64::from(src_w) / u64::from(dst_w)) as u32;
            let x1 = ((u64::from(dx + 1) * u64::from(src_w) / u64::from(dst_w)) as u32)
                .max(x0 + 1)
                .min(src_w);
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            let mut sum_a = 0u64;
            let mut count = 0u64;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let px = src.get_pixel(sx, sy);
                    let a = u64::from(px[3]);
                    sum_r += u64::from(px[0]) * a;
                    sum_g += u64::from(px[1]) * a;
                    sum_b += u64::from(px[2]) * a;
                    sum_a += a;
                    count += 1;
                }
            }
            let out_a = ((sum_a + count / 2) / count).min(255) as u8;
            let out_px = if sum_a == 0 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([
                    ((sum_r + sum_a / 2) / sum_a).min(255) as u8,
                    ((sum_g + sum_a / 2) / sum_a).min(255) as u8,
                    ((sum_b + sum_a / 2) / sum_a).min(255) as u8,
                    out_a,
                ])
            };
            out.put_pixel(dx, dy, out_px);
        }
    }
    out
}

fn encode_png_under_limit(
    mut rgba: image::RgbaImage,
    max_base64_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        rgba.write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .map_err(|error| format!("Could not encode image as PNG: {error}"))?;
        if bytes.len().div_ceil(3) * 4 <= max_base64_bytes {
            return Ok(bytes);
        }
        if rgba.width().max(rgba.height()) <= 1 {
            return Err("Could not fit image under the provider's byte limit".into());
        }
        rgba = resize_rgba_premultiplied(
            &rgba,
            (rgba.width() * 3 / 4).max(1),
            (rgba.height() * 3 / 4).max(1),
        );
    }
}

fn prepare_generated_image(
    bytes: Vec<u8>,
    artifact_ext: Option<&str>,
) -> Result<(Vec<u8>, ChatImage), String> {
    let (mime, decoded) = crate::core::blobs::decode_image_with_orientation(&bytes)
        .map_err(|error| error.to_string())?;
    let fitted = crate::engine::types::encode_jpeg_under_limit(
        &decoded,
        crate::engine::types::MAX_IMAGE_BASE64_BYTES,
    )?;
    let wants_jpeg = matches!(artifact_ext, Some("jpg" | "jpeg"));
    let artifact_bytes = if wants_jpeg && mime != "image/jpeg" {
        base64::engine::general_purpose::STANDARD
            .decode(&fitted.base64)
            .map_err(|error| format!("Could not decode fitted JPEG: {error}"))?
    } else {
        bytes
    };
    Ok((artifact_bytes, fitted))
}

#[cfg(test)]
fn fit_jpeg(bytes: &[u8]) -> Result<ChatImage, String> {
    prepare_generated_image(bytes.to_vec(), None).map(|(_, fitted)| fitted)
}

fn generated_image_result(base64: &str, text: &str) -> String {
    format!("[GENERATED_IMAGE:{base64}]\n{text}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::blobs::write_blob_for_test;
    use crate::core::events::EventRow;
    use crate::llm::tool_names as tn;
    use crate::llm::tools::{
        get_default_tools, get_save_thread_image_tool, get_view_image_tool, ToolCapabilities,
    };
    use std::path::Path;

    fn png_with_marker(marker: u8) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(1, 1, image::Rgba([marker, 12, 34, 255]))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn generated_rgba_png_is_persisted_as_jpeg_and_corrupt_output_is_refused() {
        let fitted = fit_jpeg(&png_with_marker(8)).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&fitted.base64)
            .unwrap();
        assert_eq!(
            crate::core::blobs::sniff_image_mime(&bytes),
            Some("image/jpeg")
        );
        assert!(image::load_from_memory(&bytes).is_ok());
        assert!(fit_jpeg(&[1, 2, 3]).is_err());
    }

    #[test]
    fn generated_transparent_png_artifact_keeps_png_and_alpha_while_inline_result_is_jpeg() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 0]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let raw = png.into_inner();

        let (artifact, inline) = prepare_generated_image(raw.clone(), Some("png")).unwrap();
        assert_eq!(artifact, raw);
        assert_eq!(
            crate::core::blobs::sniff_image_mime(&artifact),
            Some("image/png")
        );
        assert_eq!(
            image::load_from_memory(&artifact)
                .unwrap()
                .to_rgba8()
                .get_pixel(0, 0)[3],
            0
        );
        let inline_bytes = base64::engine::general_purpose::STANDARD
            .decode(&inline.base64)
            .unwrap();
        assert_eq!(
            crate::core::blobs::sniff_image_mime(&inline_bytes),
            Some("image/jpeg")
        );

        let (jpg_artifact, _) = prepare_generated_image(raw, Some("jpg")).unwrap();
        assert_eq!(
            crate::core::blobs::sniff_image_mime(&jpg_artifact),
            Some("image/jpeg")
        );
    }

    #[test]
    fn image_edit_keeps_png_bytes_and_converts_a_real_tiff() {
        let png = png_with_marker(4);
        assert_eq!(fit_edit_image(png.clone()).unwrap(), png);
        let mut tiff = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(2, 1)
            .write_to(&mut tiff, image::ImageFormat::Tiff)
            .unwrap();
        let jpeg = fit_edit_image(tiff.into_inner()).unwrap();
        assert_eq!(
            crate::core::blobs::sniff_image_mime(&jpeg),
            Some("image/jpeg")
        );
        assert!(image::load_from_memory(&jpeg).is_ok());
        assert!(fit_edit_image(b"II*\0".to_vec()).is_err());
    }

    fn message_event_with_blobs(workspace: &Path, n: u8) -> (Vec<String>, EventRow) {
        let markers: Vec<u8> = (0..n).collect();
        message_event_from_markers(workspace, &markers)
    }

    fn message_event_from_markers(workspace: &Path, markers: &[u8]) -> (Vec<String>, EventRow) {
        let hashes: Vec<String> = markers
            .iter()
            .map(|m| {
                write_blob_for_test(workspace, &png_with_marker(*m))
                    .unwrap()
                    .hash
            })
            .collect();
        let event = EventRow::new(
            "MessageReceived",
            serde_json::json!({
                "text": "hi",
                "user_image_hashes": hashes,
            }),
        );
        (hashes, event)
    }

    #[test]
    fn resolve_thread_image_refs_returns_only_requested_indices() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 3);
        let events = vec![event];

        let resolved = resolve_thread_image_refs(
            tmp.path(),
            &events,
            &["thread:1".to_string(), "thread:3".to_string()],
        )
        .unwrap();

        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].mime_type, "image/png");
        assert_eq!(resolved[1].mime_type, "image/png");
        assert_ne!(resolved[0].base64, resolved[1].base64);
    }

    #[test]
    fn resolve_thread_image_refs_empty_input_returns_empty() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 1);
        let events = vec![event];
        let resolved = resolve_thread_image_refs(tmp.path(), &events, &[]).unwrap();
        assert!(resolved.is_empty());
    }

    #[test]
    fn resolve_thread_image_refs_invalid_index_errors() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 1);
        let events = vec![event];
        let err = resolve_thread_image_refs(tmp.path(), &events, &["thread:5".to_string()])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("thread:5") || err.contains("not found"),
            "error should mention missing index, got: {}",
            err
        );
    }

    #[test]
    fn resolve_thread_image_refs_rejects_zero_index() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 1);
        let events = vec![event];
        let err = resolve_thread_image_refs(tmp.path(), &events, &["thread:0".to_string()])
            .unwrap_err()
            .to_string();
        assert!(
            err.to_lowercase().contains("1 or greater") || err.contains("thread:0"),
            "error should reject zero, got: {}",
            err
        );
    }

    #[test]
    fn resolve_thread_image_refs_rejects_unknown_format() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 1);
        let events = vec![event];
        let err =
            resolve_thread_image_refs(tmp.path(), &events, &["artifacts/foo.png".to_string()])
                .unwrap_err()
                .to_string();
        assert!(
            err.contains("thread:") && err.contains("img-"),
            "error should name both accepted forms, got: {}",
            err
        );
    }

    #[test]
    fn a_handle_and_its_thread_index_name_the_same_image() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 3);
        let events = vec![event];

        let walked = crate::core::events::walk_thread_images(tmp.path(), &events);
        let second = &walked[1];
        assert!(second.handle.starts_with("img-"), "{}", second.handle);

        let by_handle =
            resolve_thread_image_refs(tmp.path(), &events, std::slice::from_ref(&second.handle))
                .unwrap();
        let by_index =
            resolve_thread_image_refs(tmp.path(), &events, &["thread:2".to_string()]).unwrap();
        assert_eq!(by_handle[0].base64, by_index[0].base64);
    }

    #[test]
    fn a_handle_survives_the_renumbering_that_breaks_thread_n() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 2);
        let events = vec![event];

        let target = crate::core::events::walk_thread_images(tmp.path(), &events)[0]
            .handle
            .clone();
        let before =
            resolve_thread_image_refs(tmp.path(), &events, std::slice::from_ref(&target)).unwrap();
        let before_by_index =
            resolve_thread_image_refs(tmp.path(), &events, &["thread:1".to_string()]).unwrap();
        assert_eq!(before[0].base64, before_by_index[0].base64);

        let (_older_hashes, older) = message_event_from_markers(tmp.path(), &[40, 41]);
        let shifted = vec![older, events.into_iter().next().unwrap()];

        let after = resolve_thread_image_refs(tmp.path(), &shifted, &[target]).unwrap();
        assert_eq!(
            after[0].base64, before[0].base64,
            "the handle must still name its own image"
        );
        let now_at_index_1 =
            resolve_thread_image_refs(tmp.path(), &shifted, &["thread:1".to_string()]).unwrap();
        assert_ne!(
            now_at_index_1[0].base64, before[0].base64,
            "this test is only meaningful if thread:1 really did move"
        );
    }

    #[test]
    fn a_user_images_handle_comes_from_the_hash_the_payload_already_carries() {
        use crate::core::events::{image_handle, ImageRef};
        let tmp = tempfile::TempDir::new().unwrap();
        let (hashes, event) = message_event_with_blobs(tmp.path(), 2);
        let events = vec![event];

        let walked = crate::core::events::walk_thread_images(tmp.path(), &events);
        for (i, hash) in hashes.iter().enumerate() {
            assert_eq!(walked[i].handle, image_handle(ImageRef::BlobHash(hash)));
        }
        let meta = crate::core::events::walk_thread_images_meta(tmp.path(), &events);
        assert_eq!(meta[0].handle, walked[0].handle);
        assert_eq!(meta[1].handle, walked[1].handle);
    }

    #[test]
    fn an_unknown_handle_is_refused_rather_than_falling_back_to_a_position() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 2);
        let events = vec![event];

        let err =
            resolve_thread_image_refs(tmp.path(), &events, &["img-0000000000000000".to_string()])
                .unwrap_err()
                .to_string();
        assert!(err.contains("not found"), "got: {}", err);
        assert!(err.contains("2 images total"), "got: {}", err);
    }

    #[test]
    fn an_artifact_path_that_merely_starts_with_img_is_not_a_handle() {
        assert!(!is_thread_image_ref("img-cat.png"));
        assert!(!is_thread_image_ref("img-notes/screenshot.png"));
        assert!(!is_thread_image_ref("img-"));
        assert!(is_thread_image_ref("img-abc"));
        assert!(is_thread_image_ref("img-0123456789abcdef"));
        assert!(is_thread_image_ref("thread:2"));
    }

    #[test]
    fn a_handle_resolves_whatever_case_the_model_writes_it_in() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 2);
        let events = vec![event];

        let handle = crate::core::events::walk_thread_images(tmp.path(), &events)[1]
            .handle
            .clone();
        let hex = handle.strip_prefix("img-").expect("handle is prefixed");
        let shouted = format!("img-{}", hex.to_uppercase());
        assert_ne!(shouted, handle, "the fixture must have hex letters in it");

        let lower =
            resolve_thread_image_refs(tmp.path(), &events, std::slice::from_ref(&handle)).unwrap();
        let upper = resolve_thread_image_refs(tmp.path(), &events, &[shouted]).unwrap();
        assert_eq!(lower[0].base64, upper[0].base64);
    }

    #[test]
    fn a_truncated_handle_does_not_resolve() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 2);
        let events = vec![event];

        let full = crate::core::events::walk_thread_images(tmp.path(), &events)[0]
            .handle
            .clone();
        let truncated: String = full.chars().take(full.chars().count() - 4).collect();
        assert!(
            resolve_thread_image_refs(tmp.path(), &events, &[truncated]).is_err(),
            "a prefix of a handle is not a handle"
        );
    }

    #[test]
    fn view_image_tool_advertises_the_handle_and_still_accepts_thread_n() {
        let tool = get_view_image_tool();
        let desc = tool.parameters["properties"]["image"]["description"]
            .as_str()
            .unwrap();
        assert!(desc.contains("img-"), "must advertise the handle: {desc}");
        assert!(desc.contains("thread:"), "must keep thread:N: {desc}");
    }

    #[test]
    fn view_image_tool_definition() {
        let tool = get_view_image_tool();
        assert_eq!(tool.name, tn::VIEW_IMAGE);
        let props = tool.parameters.get("properties").unwrap();
        assert!(props.get("image").is_some(), "must declare an `image` arg");
        let required = tool.parameters.get("required").unwrap().as_array().unwrap();
        assert_eq!(required.len(), 1);
        assert!(required.iter().any(|v| v.as_str() == Some("image")));
        let lower = tool.description.to_lowercase();
        assert!(
            lower.contains("view") || lower.contains("see"),
            "description should explain it brings an image back into view: {}",
            tool.description
        );
    }

    #[test]
    fn view_image_pipeline_produces_a_vision_sentinel() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_hashes, event) = message_event_with_blobs(tmp.path(), 2);
        let events = vec![event];

        let img = resolve_thread_image_refs(tmp.path(), &events, &["thread:2".to_string()])
            .unwrap()
            .pop()
            .unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&img.base64)
            .unwrap();
        let sentinel =
            crate::engine::tools::files::encode_image_for_read(bytes, &img.mime_type).unwrap();

        let parsed = crate::engine::tools::files::parse_image_content_marker(&sentinel);
        assert!(
            parsed.is_some(),
            "view_image output must be a vision sentinel the loop lifts into an image block, got: {}",
            &sentinel[..sentinel.len().min(60)]
        );
        let (media_type, b64) = parsed.unwrap();
        assert!(
            media_type.starts_with("image/"),
            "media type: {}",
            media_type
        );
        assert!(!b64.is_empty(), "sentinel must carry base64 image data");
    }

    #[test]
    fn run_coding_agent_tool_has_optional_images_parameter() {
        let tools = get_default_tools(&ToolCapabilities::all_open());
        let tool = tools
            .iter()
            .find(|t| t.name == tn::RUN_CODING_AGENT)
            .expect("run_coding_agent tool must be registered");

        let props = tool.parameters.get("properties").unwrap();
        let images = props
            .get("images")
            .expect("run_coding_agent must declare an `images` parameter");

        assert_eq!(
            images.get("type").and_then(|v| v.as_str()),
            Some("array"),
            "images must be an array"
        );

        let items = images.get("items").expect("images must declare items");
        assert_eq!(
            items.get("type").and_then(|v| v.as_str()),
            Some("string"),
            "image refs must be strings"
        );

        let required = tool.parameters.get("required").unwrap().as_array().unwrap();
        assert!(
            !required.iter().any(|v| v.as_str() == Some("images")),
            "images must be optional"
        );
    }

    #[test]
    fn generated_image_marker_format() {
        let b64 = "dGVzdA==";
        let output = generated_image_result(b64, "Image generated.");
        let split = crate::engine::ports::agent_loop::split_tool_result(&output);
        assert_eq!(split.images, vec![b64.to_string()]);
        assert_eq!(split.llm_text, "Image generated.");
    }

    #[tokio::test]
    async fn an_image_reference_never_reads_the_loose_data_root() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };

        if !in_engine_child(
            "engine::tools::image::tests::an_image_reference_never_reads_the_loose_data_root",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let data = engine.workspace_path.join(crate::core::DATA_DIR);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(".env"), "SECRET=1").unwrap();

        let read = engine
            .resolve_image_reference(".env", uuid::Uuid::new_v4())
            .await;
        assert!(read.is_err(), "a bare name must not read data/.env");

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[test]
    fn save_thread_image_tool_definition() {
        let tool = get_save_thread_image_tool();
        assert_eq!(tool.name, "save_thread_image");
        let props = tool.parameters.get("properties").unwrap();
        assert!(props.get("image").is_some());
        assert!(props.get("path").is_some());
        let required = tool.parameters.get("required").unwrap().as_array().unwrap();
        assert_eq!(required.len(), 2);
        assert!(required.iter().any(|v| v.as_str() == Some("image")));
        assert!(required.iter().any(|v| v.as_str() == Some("path")));
    }

    #[test]
    fn save_path_examples_are_data_paths() {
        let save_thread_image = get_save_thread_image_tool();
        let generate_image = crate::llm::tools::get_image_generation_tool();
        for desc in [
            &save_thread_image.parameters["properties"]["path"]["description"],
            &generate_image.parameters["properties"]["save_as_artifact"]["description"],
        ] {
            let desc = desc.as_str().unwrap();
            assert!(desc.contains("(e.g. 'artifacts/"), "{desc}");
        }
    }

    #[test]
    fn looks_like_description_prompt_blocks_describe_variants() {
        let blocked = [
            "describe this image in detail",
            "Describe the screenshot",
            "describe this image in detail, focus on any UI elements",
            "  Analyse what's shown here",
            "ANALYZE the chart",
            "summarize the contents of this picture",
            "transcribe the text in this image",
            "what is in this image?",
            "what's in this picture",
            "what does this screenshot show",
            "what do you see here",
            "tell me about this image",
            "tell me what the diagram represents",
            "identify the objects in this photo",
            "explain this UI",
            "read the labels in the picture",
        ];
        for prompt in blocked {
            assert!(
                looks_like_description_prompt(prompt),
                "expected to block describe-like prompt: {:?}",
                prompt
            );
        }
    }

    #[test]
    fn looks_like_description_prompt_allows_real_generation_prompts() {
        let allowed = [
            "a robot describing a painting in a museum",
            "a chart that summarizes Q3 revenue",
            "an isometric illustration of a UI dashboard",
            "edit this photo to make the sky purple",
            "transcript-style title card for a podcast",
            "a sunset over mountains, painterly",
            "logo for an analyser product",
        ];
        for prompt in allowed {
            assert!(
                !looks_like_description_prompt(prompt),
                "should not block generation prompt: {:?}",
                prompt
            );
        }
    }

    #[test]
    fn generate_image_tool_description_warns_against_vision_misuse() {
        use crate::llm::tools::get_image_generation_tool;
        let tool = get_image_generation_tool();
        let lower = tool.description.to_lowercase();
        const REQUIRED: &[&str] = &["not a vision", "not for"];
        assert!(
            REQUIRED.iter().any(|m| lower.contains(m)),
            "tool description must contain one of {:?} so the LLM is told it is \
             not a vision/analysis tool. Got: {}",
            REQUIRED,
            tool.description
        );
        assert!(
            lower.contains("describe") && lower.contains("directly"),
            "tool description must instruct the model to describe images \
             directly with native vision. Got: {}",
            tool.description
        );
    }

    #[test]
    fn fit_edit_image_preserves_transparent_webp() {
        let mut webp = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 0]))
            .write_to(&mut webp, image::ImageFormat::WebP)
            .unwrap();
        let raw = webp.into_inner();
        let fitted = fit_edit_image(raw).expect("transparent WebP should pass through");
        assert_eq!(
            crate::core::blobs::sniff_image_mime(&fitted),
            Some("image/webp")
        );
        let decoded = image::load_from_memory(&fitted).unwrap().to_rgba8();
        assert_eq!(decoded.get_pixel(0, 0)[3], 0, "alpha must be preserved");
    }

    #[test]
    fn fit_edit_image_preserves_transparency_when_fitting_oversized_webp() {
        // Build a noisy transparent WebP larger than a tight byte limit so it must be re-encoded.
        let img = image::RgbaImage::from_fn(64, 64, |x, y| {
            let alpha = if x < 32 { 0 } else { 255 };
            image::Rgba([
                ((x * 37 + y * 17) % 256) as u8,
                ((x * 13 + y * 53) % 256) as u8,
                ((x * 29 + y * 7) % 256) as u8,
                alpha,
            ])
        });
        let mut webp = std::io::Cursor::new(Vec::new());
        img.write_to(&mut webp, image::ImageFormat::WebP).unwrap();
        let raw = webp.into_inner();
        let tight_limit = raw.len().div_ceil(3) * 4 - 4;
        let fitted = fit_edit_image_to_limit(raw, tight_limit)
            .expect("oversized transparent WebP should fit as PNG");
        assert_eq!(
            crate::core::blobs::sniff_image_mime(&fitted),
            Some("image/png")
        );
        assert!(fitted.len().div_ceil(3) * 4 <= tight_limit);
        let decoded = image::load_from_memory(&fitted).unwrap().to_rgba8();
        assert!(
            decoded.pixels().any(|pixel| pixel[3] < 255),
            "transparency must be preserved after fitting"
        );
    }

    #[test]
    fn resize_rgba_premultiplied_avoids_dark_fringe_on_transparent_black() {
        let img = image::RgbaImage::from_fn(4, 2, |x, _| {
            if x < 2 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([255, 255, 255, 255])
            }
        });
        let resized = resize_rgba_premultiplied(&img, 1, 1);
        let px = resized.get_pixel(0, 0);
        assert!(
            px[3] > 0 && px[3] < 255,
            "expected partial alpha, got {px:?}"
        );
        assert!(
            px[0] >= 250 && px[1] >= 250 && px[2] >= 250,
            "edge color must not darken from transparent black pixels, got {px:?}"
        );

        let translucent = image::RgbaImage::from_pixel(4, 4, image::Rgba([180, 180, 180, 2]));
        let resized_translucent = resize_rgba_premultiplied(&translucent, 2, 2);
        assert_eq!(
            *resized_translucent.get_pixel(0, 0),
            image::Rgba([180, 180, 180, 2]),
            "uniformly translucent pixels must keep exact RGB without 8-bit quantization"
        );
    }
}

use base64::Engine as _;

use crate::core::blobs::resolve_blob;
use crate::engine::types::ChatImageExt as _;
use crate::llm::{ContentBlock, MessageContent};

const MAX_TOTAL_IMAGE_BASE64: usize = 10_000_000;

pub(super) const MAX_HISTORY_IMAGE_MESSAGES: usize = 3;

pub(super) fn image_recency_cutoff(
    all_prior: &[crate::core::store::SessionMessage],
    max_messages: usize,
) -> usize {
    let user_count = all_prior.iter().filter(|m| m.role == "user").count();
    user_count.saturating_sub(max_messages)
}

pub(super) fn filter_recent_history_image_hashes(
    all_prior: &[crate::core::store::SessionMessage],
    max_messages: usize,
) -> Vec<Vec<String>> {
    let cutoff = image_recency_cutoff(all_prior, max_messages);
    all_prior
        .iter()
        .filter(|m| m.role == "user")
        .skip(cutoff)
        .filter(|m| !m.user_image_hashes.is_empty())
        .map(|m| m.user_image_hashes.clone())
        .collect()
}

pub(super) fn image_content_block(img: crate::engine::types::ChatImage) -> ContentBlock {
    ContentBlock::Image {
        source_type: "base64".to_string(),
        media_type: img.mime_type,
        data: img.base64,
    }
}

pub(crate) use crate::engine::ports::chat::{current_image_handles, handles_note};

pub(super) async fn prepare_user_content_with_images(
    user_message_text: String,
    workspace: &std::path::Path,
    history_image_hashes: Vec<Vec<String>>,
    current_images: Option<&[crate::engine::types::ChatImage]>,
) -> Result<MessageContent, tokio::task::JoinError> {
    prepare_user_content_with_images_cancellable(
        user_message_text,
        workspace,
        history_image_hashes,
        current_images,
        crate::tokio_util::sync::CancellationToken::new(),
    )
    .await
}

pub(super) async fn prepare_user_content_with_images_cancellable(
    user_message_text: String,
    workspace: &std::path::Path,
    history_image_hashes: Vec<Vec<String>>,
    current_images: Option<&[crate::engine::types::ChatImage]>,
    cancel_token: crate::tokio_util::sync::CancellationToken,
) -> Result<MessageContent, tokio::task::JoinError> {
    let workspace = workspace.to_path_buf();
    let current_images = current_images.map(<[_]>::to_vec);
    tokio::task::spawn_blocking(move || {
        if cancel_token.is_cancelled() {
            return MessageContent::Text(user_message_text);
        }
        let handles = current_images
            .as_deref()
            .map(|images| current_image_handles(&workspace, images))
            .unwrap_or_default();
        build_user_content_with_images_inner(
            user_message_text,
            &workspace,
            &history_image_hashes,
            current_images.as_deref(),
            &handles,
            Some(&cancel_token),
        )
    })
    .await
}

#[cfg(test)]
fn build_user_content_with_images(
    user_message_text: String,
    workspace: &std::path::Path,
    history_image_hashes: &[Vec<String>],
    current_images: Option<&[crate::engine::types::ChatImage]>,
    current_handles: &[Option<String>],
) -> MessageContent {
    build_user_content_with_images_inner(
        user_message_text,
        workspace,
        history_image_hashes,
        current_images,
        current_handles,
        None,
    )
}

fn build_user_content_with_images_inner(
    mut user_message_text: String,
    workspace: &std::path::Path,
    history_image_hashes: &[Vec<String>],
    current_images: Option<&[crate::engine::types::ChatImage]>,
    current_handles: &[Option<String>],
    cancel_token: Option<&crate::tokio_util::sync::CancellationToken>,
) -> MessageContent {
    let mut history_blocks: Vec<ContentBlock> = Vec::new();
    let mut history_sent_handles: Vec<String> = Vec::new();
    let mut history_omitted_handles: Vec<String> = Vec::new();
    let mut current_blocks: Vec<ContentBlock> = Vec::new();
    let mut sent_handles: Vec<String> = Vec::new();
    let mut total_image_bytes: usize = 0;

    // Reserve the budget for the current turn before considering older images.
    let mut omitted_invalid = 0;
    let mut omitted_budget = 0;
    for (i, img) in current_images.unwrap_or_default().iter().enumerate() {
        if cancel_token.is_some_and(crate::tokio_util::sync::CancellationToken::is_cancelled) {
            return MessageContent::Text(user_message_text);
        }
        match img.clone().try_fit_for_llm() {
            Ok(fitted) if total_image_bytes + fitted.base64.len() <= MAX_TOTAL_IMAGE_BASE64 => {
                total_image_bytes += fitted.base64.len();
                current_blocks.push(image_content_block(fitted));
                sent_handles.extend(current_handles.get(i).cloned().flatten());
            }
            Ok(_) => omitted_budget += 1,
            Err(error) => {
                log_legacy!("[Chat] Omitted a current image: {error}");
                omitted_invalid += 1;
            }
        }
    }
    if omitted_invalid != 0 {
        if !user_message_text.is_empty() {
            user_message_text.push_str("\n\n");
        }
        let noun = if omitted_invalid == 1 {
            "image"
        } else {
            "images"
        };
        user_message_text.push_str(&format!(
            "[{omitted_invalid} attached {noun} could not be included. Ask the user to attach them again if needed.]"
        ));
    }
    if omitted_budget != 0 {
        if !user_message_text.is_empty() {
            user_message_text.push_str("\n\n");
        }
        let noun = if omitted_budget == 1 {
            "image"
        } else {
            "images"
        };
        user_message_text.push_str(&format!(
            "[{omitted_budget} attached {noun} omitted because the total image size limit was exceeded. Ask the user to send fewer or smaller images if needed.]"
        ));
    }

    for hashes in history_image_hashes.iter() {
        for hash in hashes.iter() {
            if cancel_token.is_some_and(crate::tokio_util::sync::CancellationToken::is_cancelled) {
                return MessageContent::Text(user_message_text);
            }
            let handle =
                crate::core::events::image_handle(crate::core::events::ImageRef::BlobHash(hash));
            let Some(blob) = resolve_blob(workspace, hash) else {
                log_legacy!(
                    "[Chat] History image {} has no blob on disk, so the model sees the text without it",
                    hash
                );
                history_omitted_handles.push(handle);
                continue;
            };
            let bytes = match std::fs::read(&blob.path) {
                Ok(b) => b,
                Err(e) => {
                    log_legacy!(
                        "[Chat] Cannot read history image blob {}: {}. The model sees the text without it",
                        blob.path.display(),
                        e
                    );
                    history_omitted_handles.push(handle);
                    continue;
                }
            };
            let fitted = crate::engine::types::ChatImage {
                base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                mime_type: blob.mime,
            }
            .try_fit_for_llm();
            let fitted = match fitted {
                Ok(fitted) => fitted,
                Err(error) => {
                    log_legacy!("[Chat] Omitted history image {hash}: {error}");
                    history_omitted_handles.push(handle);
                    continue;
                }
            };
            if total_image_bytes + fitted.base64.len() > MAX_TOTAL_IMAGE_BASE64 {
                history_omitted_handles.push(handle);
                continue;
            }
            total_image_bytes += fitted.base64.len();
            history_blocks.push(image_content_block(fitted));
            history_sent_handles.push(handle);
        }
    }

    if !history_omitted_handles.is_empty() {
        if !user_message_text.is_empty() {
            user_message_text.push_str("\n\n");
        }
        let noun = if history_omitted_handles.len() == 1 {
            "image"
        } else {
            "images"
        };
        user_message_text.push_str(&format!(
            "[Earlier {noun} {} could not be included.]",
            history_omitted_handles.join(", ")
        ));
    }

    let history_count = history_blocks.len();
    let current_count = current_blocks.len();
    let total = history_count + current_count;

    if total == 0 {
        return MessageContent::Text(user_message_text);
    }

    let read_instruction = "Read all text and content from every image. Do NOT ask the user to provide details visible in the images.";
    let read_instruction_single = "Read all text and content from the image. Do NOT ask the user to provide details visible in the image.";

    let stale_warning = "IMPORTANT: These images may not reflect current state — code, UI, or configuration may have changed since they were sent. Do NOT assume they show current state.";

    let handles_note = handles_note(&sent_handles);
    let history_handles_note = self::handles_note(&history_sent_handles);

    let hint = if history_count > 0 && current_count > 0 {
        format!(
            "\n\n[{} images total: {} from earlier in the conversation{}, {} attached to current message{}. {} {}]",
            total,
            history_count,
            history_handles_note,
            current_count,
            handles_note,
            read_instruction,
            stale_warning,
        )
    } else if current_count > 0 {
        if current_count == 1 {
            format!(
                "\n\n[1 image attached to this message{}. {}]",
                handles_note, read_instruction_single
            )
        } else {
            format!(
                "\n\n[{} images attached to this message{}. {}]",
                current_count, handles_note, read_instruction
            )
        }
    } else {
        if history_count == 1 {
            format!(
                "\n\n[1 image from earlier in the conversation{}. {} {}]",
                history_handles_note, read_instruction_single, stale_warning
            )
        } else {
            format!(
                "\n\n[{} images from earlier in the conversation{}. {} {}]",
                history_count, history_handles_note, read_instruction, stale_warning
            )
        }
    };

    let mut blocks = vec![ContentBlock::Text {
        text: format!("{}{}", user_message_text, hint),
    }];

    if history_count > 0 && current_count > 0 {
        blocks.extend(history_blocks);
        blocks.push(ContentBlock::Text {
            text: format!(
                "[Below: {} attached to current message{}]",
                if current_count == 1 {
                    "image"
                } else {
                    "images"
                },
                handles_note,
            ),
        });
        blocks.extend(current_blocks);
    } else {
        blocks.extend(history_blocks);
        blocks.extend(current_blocks);
    }

    MessageContent::Blocks(blocks)
}

#[cfg(test)]
#[path = "images_tests.rs"]
mod tests;

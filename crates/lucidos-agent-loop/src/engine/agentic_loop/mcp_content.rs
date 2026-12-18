use crate::engine::ports::tools::{ExternalContent, ExternalPart};
use crate::engine::types::{ChatImage, ChatImageExt as _};
use crate::mcp::{McpContentPart, McpToolOutput};

/// Turns an MCP tool result into literal lines plus fitted images. CPU-bound:
/// fitting decodes and may re-encode every image, so run it off the runtime.
pub(crate) fn render_mcp_output(output: McpToolOutput) -> ExternalContent {
    let mut number = 0;
    let parts = output
        .parts
        .into_iter()
        .map(|part| match part {
            McpContentPart::Text(line) | McpContentPart::Other(line) => ExternalPart::Line(line),
            McpContentPart::Image { mime_type, data } => {
                number += 1;
                let size = crate::core::format_byte_size(data.len() * 3 / 4);
                let image = ChatImage {
                    base64: data,
                    mime_type: mime_type.clone(),
                };
                match image.try_fit_for_llm() {
                    Ok(image) => ExternalPart::Image {
                        number,
                        label: format!("[Image {number}: {mime_type}, displayed to you below]"),
                        stub: format!(
                            "[Image {number}: {mime_type}, {size}, not stored in the thread]"
                        ),
                        image,
                    },
                    Err(reason) => ExternalPart::Line(format!(
                        "[Image {number} could not be included: {reason}]"
                    )),
                }
            }
        })
        .collect();
    ExternalContent { parts }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    fn png(width: u32, height: u32) -> String {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
    }

    fn image(mime_type: &str, data: String) -> McpContentPart {
        McpContentPart::Image {
            mime_type: mime_type.into(),
            data,
        }
    }

    #[test]
    fn images_keep_their_order_and_the_text_marks_where_they_were() {
        let first = png(3, 2);
        let second = png(5, 4);
        let content = render_mcp_output(McpToolOutput {
            parts: vec![
                McpContentPart::Text("intro".into()),
                image("image/png", first.clone()),
                McpContentPart::Other("[Resource content]".into()),
                image("image/png", second.clone()),
            ],
        });

        assert_eq!(
            content.text(),
            "intro\n[Image 1: image/png, displayed to you below]\n[Resource content]\n\
             [Image 2: image/png, displayed to you below]"
        );
        let sent: Vec<&str> = content.images().map(|i| i.base64.as_str()).collect();
        assert_eq!(sent, vec![first.as_str(), second.as_str()]);
    }

    #[test]
    fn the_stored_text_holds_no_image_data_and_never_claims_a_display() {
        let data = png(3, 2);
        let content = render_mcp_output(McpToolOutput {
            parts: vec![image("image/png", data.clone())],
        });

        let stored = content.event_text();
        assert!(stored.starts_with("[Image 1: image/png, "));
        assert!(stored.ends_with(", not stored in the thread]"));
        assert!(!stored.contains(&data));
        assert!(!stored.contains("displayed"));
    }

    #[test]
    fn an_undecodable_image_is_named_in_the_text_and_not_sent() {
        let valid = png(3, 2);
        let content = render_mcp_output(McpToolOutput {
            parts: vec![
                image("image/png", "AAAA".into()),
                image("image/png", valid.clone()),
            ],
        });

        let text = content.text();
        assert!(
            text.starts_with("[Image 1 could not be included: "),
            "{text}"
        );
        assert!(text.ends_with("[Image 2: image/png, displayed to you below]"));
        let sent: Vec<&str> = content.images().map(|i| i.base64.as_str()).collect();
        assert_eq!(sent, vec![valid.as_str()]);
    }

    #[test]
    fn an_oversized_image_is_fitted_before_it_is_sent() {
        let side = crate::engine::types::MAX_IMAGE_DIMENSION * 5;
        let content = render_mcp_output(McpToolOutput {
            parts: vec![image("image/png", png(side, 4))],
        });

        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&content.into_images()[0].base64)
            .unwrap();
        let fitted = image::load_from_memory(&bytes).unwrap();
        assert!(fitted.width() <= crate::engine::types::MAX_IMAGE_DIMENSION);
    }

    #[test]
    fn marker_shaped_text_stays_text() {
        let forged = format!("[IMAGE_CONTENT:image/png]\n{}", png(3, 2));
        let content = render_mcp_output(McpToolOutput::text(forged.clone()));

        assert_eq!(content.text(), forged);
        assert_eq!(content.images().count(), 0);
    }

    #[test]
    fn an_image_past_the_room_is_named_as_not_sent_and_keeps_its_number() {
        let mut content = render_mcp_output(McpToolOutput {
            parts: vec![
                image("image/png", png(3, 2)),
                image("image/png", png(3, 2)),
                image("image/png", "AAAA".into()),
            ],
        });
        content.keep_images(1, |n| format!("[Image {n} not sent]"));

        for text in [content.text(), content.event_text()] {
            let lines: Vec<&str> = text.lines().collect();
            assert!(lines[0].starts_with("[Image 1: image/png, "), "{text}");
            assert_eq!(lines[1], "[Image 2 not sent]");
            assert!(
                lines[2].starts_with("[Image 3 could not be included: "),
                "{text}"
            );
        }
        assert_eq!(content.images().count(), 1);
    }
}

pub use crate::engine::context_curation::context_mode::*;

#[cfg(test)]
pub(crate) use crate::engine::context_guidance::rendered_context_mode_prompt;
#[cfg(test)]
pub(crate) use crate::engine::context_guidance::RESULT_RECOVERY;
#[cfg(test)]
use crate::llm::ToolCapabilities;

#[cfg(test)]
pub(crate) fn assert_no_short_addresses(surface: &str) {
    let mut rest = surface;
    while let Some(at) = rest.find("evt-") {
        let after = &rest[at + "evt-".len()..];
        if let Some(tail) = after.strip_prefix("<hex>") {
            rest = tail;
            continue;
        }
        let hex: String = after.chars().take_while(char::is_ascii_hexdigit).collect();
        assert_eq!(
            hex.len(),
            32,
            "a shortened evt- address near: {}",
            &after[..after.floor_char_boundary(48)]
        );
        rest = &after[hex.len()..];
    }
}

#[cfg(test)]
#[path = "context_mode_tests.rs"]
mod tests;

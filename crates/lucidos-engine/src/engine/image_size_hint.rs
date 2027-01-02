use std::io::BufReader;
use std::sync::LazyLock;

use regex::Regex;

use crate::core::pinned_path::PinnedPath;
use crate::engine::thread_events::QuestionOption;
use crate::engine::LucidosEngine;

static IMAGE_DESTINATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"!\[[^\]\n]*\]\(\s*(?:<([^>\n]+)>|([^\s)<>]+))").expect("valid regex")
});

static CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"```[\s\S]*?```|~~~[\s\S]*?~~~|`[^`\n]+`").expect("valid regex"));

/// INVARIANT: The largest side the frontend accepts in a hint (five digits).
const MAX_SIDE: u32 = 99_999;

pub fn add_size_hints(markdown: &str, size_of: impl Fn(&str) -> Option<(u32, u32)>) -> String {
    let code: Vec<_> = CODE.find_iter(markdown).map(|m| m.range()).collect();
    let mut out = String::with_capacity(markdown.len());
    let mut copied_to = 0;
    for caps in IMAGE_DESTINATION.captures_iter(markdown) {
        let Some(dest) = caps.get(1).or_else(|| caps.get(2)) else {
            continue;
        };
        if code.iter().any(|r| r.contains(&dest.start())) {
            continue;
        }
        let Some((w, h)) = hint_for(dest.as_str(), &size_of) else {
            continue;
        };
        out.push_str(&markdown[copied_to..dest.end()]);
        out.push_str(&format!("#{w}x{h}"));
        copied_to = dest.end();
    }
    out.push_str(&markdown[copied_to..]);
    out
}

fn hint_for(dest: &str, size_of: &impl Fn(&str) -> Option<(u32, u32)>) -> Option<(u32, u32)> {
    if dest.contains('#') {
        return None;
    }
    let path = dest.split('?').next().unwrap_or(dest);
    let decoded = urlencoding::decode(path).ok()?;
    size_of(&decoded).filter(|&(w, h)| (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h))
}

#[doc(hidden)]
pub fn measure_workspace_image(
    path: &str,
    resolve: impl Fn(&str) -> Option<PinnedPath>,
) -> Option<(u32, u32)> {
    if !crate::core::is_known_data_prefix(path) || crate::core::is_path_traversal(path) {
        return None;
    }
    let file = resolve(path)?.open().ok()?;
    let mut decoder = image::ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let (w, h) = image::ImageDecoder::dimensions(&decoder);
    // INVARIANT: The browser applies the EXIF orientation, so a quarter turn swaps the
    // sides it draws. An unreadable orientation reads as none, as it does there.
    use image::metadata::Orientation::*;
    match image::ImageDecoder::orientation(&mut decoder) {
        Ok(Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH) => Some((h, w)),
        _ => Some((w, h)),
    }
}

impl LucidosEngine {
    pub fn with_image_size_hints(&self, markdown: &str) -> String {
        add_size_hints(markdown, |path| {
            measure_workspace_image(path, |p| {
                self.resolve_data_path(p).ok().map(|(_, file)| file)
            })
        })
    }

    pub fn option_with_image_size_hints(&self, option: QuestionOption) -> QuestionOption {
        QuestionOption {
            description: option.description.map(|d| self.with_image_size_hints(&d)),
            preview: option.preview.map(|p| self.with_image_size_hints(&p)),
            ..option
        }
    }
}

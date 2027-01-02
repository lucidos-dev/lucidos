//! Trailing control markers shared by coding-agent sessions and CLI hooks.

const READ: &str = "<!-- read:";
const COMMIT: &str = "<!-- commit:";
const END: &str = "-->";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMarker {
    Yes,
    No,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TurnMarkers<'a> {
    pub read: Option<ReadMarker>,
    pub commit: Option<&'a str>,
}

/// Strip the suffix of standalone marker lines outside fenced code blocks.
/// When a kind appears more than once in the suffix, the last value wins.
pub fn extract_trailing_markers(text: &str) -> (&str, TurnMarkers<'_>) {
    let suffix = scan(text);
    match (suffix.start, suffix.partial_start) {
        (Some(start), None) => (text[..start].trim_end(), suffix.markers),
        (start, Some(partial)) if marker_prefix_finished(&text[partial..]) => (
            text[..start.unwrap_or(partial)].trim_end(),
            TurnMarkers::default(),
        ),
        _ => (text, TurnMarkers::default()),
    }
}

pub fn strip_trailing_markers(text: &str) -> &str {
    extract_trailing_markers(text).0
}

/// Byte index before any complete or partial trailer and its leading whitespace.
/// The buffer must keep the withheld tail so later prose can make it literal.
pub fn streaming_holdback_index(text: &str) -> usize {
    let suffix = scan(text);
    text[..suffix.start.or(suffix.partial_start).unwrap_or(text.len())]
        .trim_end()
        .len()
}

#[derive(Default)]
struct Suffix<'a> {
    start: Option<usize>,
    partial_start: Option<usize>,
    markers: TurnMarkers<'a>,
}

impl<'a> Suffix<'a> {
    fn push_marker(&mut self, content: &'a str, line_start: usize) -> bool {
        let Some((comment, "")) = content.split_once(END) else {
            return false;
        };
        if let Some(value) = comment.strip_prefix(READ) {
            self.markers.read = match value.trim() {
                "yes" => Some(ReadMarker::Yes),
                "no" => Some(ReadMarker::No),
                _ => return false,
            };
        } else if let Some(subject) = comment
            .strip_prefix(COMMIT)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.markers.commit = Some(subject);
        } else {
            return false;
        }
        self.start.get_or_insert(line_start);
        true
    }
}

#[derive(Clone, Copy)]
struct Fence {
    marker: char,
    width: usize,
}

impl Fence {
    fn on_line(content: &str) -> Option<(Self, &str)> {
        let marker = content.chars().next()?;
        if !matches!(marker, '`' | '~') {
            return None;
        }
        let rest = content.trim_start_matches(marker);
        let width = content.len() - rest.len();
        (width >= 3).then_some((Self { marker, width }, rest))
    }
}

fn scan(text: &str) -> Suffix<'_> {
    let mut suffix = Suffix::default();
    let mut fence: Option<(Fence, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if line.trim().is_empty() {
            continue;
        }
        let content = line.trim_start_matches(' ');
        let indent = line.len() - content.len();
        let content = content.trim_end();
        fence = fence.filter(|(_, margin)| indent >= *margin);
        if let Some((open, margin)) = fence {
            if indent - margin <= 3
                && Fence::on_line(content).is_some_and(|(close, rest)| {
                    close.marker == open.marker && close.width >= open.width && rest.is_empty()
                })
            {
                fence = None;
            }
        } else if indent <= 3 {
            let list_content = after_list_marker(content).unwrap_or(content);
            if let Some((open, _)) = Fence::on_line(list_content)
                .filter(|(open, info)| open.marker == '~' || !info.contains('`'))
            {
                let margin = if list_content == content {
                    0
                } else {
                    indent + content.len() - list_content.len()
                };
                fence = Some((open, margin));
            } else if suffix.push_marker(content, start) {
                continue;
            } else if !line.ends_with('\n') && could_finish_marker(content) {
                suffix.partial_start = Some(start);
                break;
            }
        }
        suffix = Suffix::default();
    }
    suffix
}

fn after_list_marker(content: &str) -> Option<&str> {
    let (marker, rest) = content.split_once(' ')?;
    let ordered = marker.strip_suffix(['.', ')']).is_some_and(|digits| {
        (1..=9).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    });
    (ordered || matches!(marker, "-" | "+" | "*")).then(|| rest.trim_start_matches(' '))
}

fn marker_prefix_finished(line: &str) -> bool {
    let content = line.trim_start_matches(' ');
    [READ, COMMIT]
        .iter()
        .any(|prefix| content.starts_with(prefix))
}

fn could_finish_marker(content: &str) -> bool {
    [READ, COMMIT].iter().any(|prefix| {
        prefix.starts_with(content) || (content.starts_with(prefix) && !content.contains(END))
    })
}

#[cfg(test)]
mod tests;

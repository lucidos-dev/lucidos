use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use super::html_tags::{html_tags, HtmlTag};

pub fn plain_text_body(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut lists: Vec<Option<u64>> = Vec::new();
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;

    let events = with_whole_html_blocks(Parser::new_ext(markdown, options));
    let tags = html_tags(&events);
    let mut tags = tags.as_slice();

    for (index, event) in events.into_iter().enumerate() {
        match event {
            Event::Text(text) | Event::Code(text) => out.push_str(&text),
            Event::Html(html) | Event::InlineHtml(html) => {
                let (here, later) = tags.split_at(tags.partition_point(|tag| tag.event == index));
                tags = later;
                push_html_text(&mut out, &html, here);
            }
            Event::SoftBreak | Event::HardBreak => out.push('\n'),
            Event::TaskListMarker(done) => out.push_str(if done { "[x] " } else { "[ ] " }),
            Event::Start(Tag::List(first)) => lists.push(first),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
                if lists.is_empty() {
                    end_block(&mut out);
                } else {
                    start_line(&mut out);
                }
            }
            Event::Start(Tag::Item) => {
                start_line(&mut out);
                match lists.last_mut() {
                    Some(Some(n)) => {
                        out.push_str(&format!("{n}. "));
                        *n += 1;
                    }
                    _ => out.push_str("• "),
                }
            }
            Event::End(TagEnd::TableCell) => out.push_str(" | "),
            Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                let row_len = out.trim_end_matches(" | ").len();
                out.truncate(row_len);
                out.push('\n');
            }
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::CodeBlock
                | TagEnd::BlockQuote(_)
                | TagEnd::HtmlBlock
                | TagEnd::Table,
            ) => end_block(&mut out),
            Event::Rule => {
                start_line(&mut out);
                end_block(&mut out);
            }
            _ => {}
        }
    }
    out.trim().to_string()
}

/// The first line of `markdown` as plain text, for a label that draws no markup.
pub fn plain_text_line(markdown: &str) -> String {
    let body = plain_text_body(markdown);
    let first_line = |text: &str| {
        let line = text.lines().map(str::trim).find(|line| !line.is_empty());
        line.map(str::to_string)
    };
    first_line(&body)
        .or_else(|| first_line(markdown))
        .unwrap_or_default()
}

/// The parser emits an HTML block line by line, and a tag can span lines.
fn with_whole_html_blocks<'a>(events: impl Iterator<Item = Event<'a>>) -> Vec<Event<'a>> {
    let mut merged: Vec<Event<'a>> = Vec::new();
    let mut block = String::new();
    for event in events {
        if let Event::Html(line) = &event {
            block.push_str(line);
            continue;
        }
        if !block.is_empty() {
            merged.push(Event::Html(std::mem::take(&mut block).into()));
        }
        merged.push(event);
    }
    merged
}

fn push_html_text(out: &mut String, html: &str, tags: &[HtmlTag]) {
    let mut from = 0;
    for tag in tags {
        out.push_str(&html[from..tag.range.start]);
        from = tag.range.end;
        if !tag.is_markup {
            out.push_str(&html[tag.range.clone()]);
        } else if tag.name == "br" {
            out.push('\n');
        }
    }
    out.push_str(&html[from..]);
}

fn start_line(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn end_block(out: &mut String) {
    let len = out.trim_end_matches('\n').len();
    out.truncate(len);
    if !out.is_empty() {
        out.push_str("\n\n");
    }
}

//! Shell words with the parts the guard cannot read held together.

use crate::engine::command_guard as guard;
use std::ops::Range;

/// Wraps the text of a `$(...)`, a backtick run or a `${...}` that holds more
/// than a name, so it stays inside one word.
pub(in crate::engine::command_guard) const OUTPUT: char = '\u{1e}';
/// Separates the words inside that run.
const OUTPUT_BREAK: char = '\u{1f}';
/// Starts a run outside quotes, which the shell may split into words.
const SPLITS: char = '\u{1d}';

/// An unread run that stands for one file name, or part of one.
pub(super) const ANY_NAME: &str = "\u{1e}\u{1e}";
/// An unread run that may stand for any path at all.
pub(super) const ANY_PATH: &str = "\u{1e}\u{18}\u{1e}";

/// `text` with each part the guard cannot read held inside one word.
pub(in crate::engine::command_guard) fn with_unread_as_words(text: &str) -> String {
    with_expansions_as_words(&with_outputs_as_words(text))
}

fn with_outputs_as_words(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut copied = 0;
    for span in guard::substitution_spans(command) {
        if !span.splices {
            continue;
        }
        out.push_str(&command[copied..span.whole.start]);
        push_output(&mut out, &command[span.body], !span.quoted);
        copied = span.whole.end;
    }
    out.push_str(&command[copied..]);
    out
}

fn push_output(out: &mut String, body: &str, splits: bool) {
    out.push(OUTPUT);
    if splits {
        out.push(SPLITS);
    }
    out.extend(
        body.chars()
            .map(|c| if is_word_syntax(c) { OUTPUT_BREAK } else { c }),
    );
    out.push(OUTPUT);
}

fn is_word_syntax(c: char) -> bool {
    c.is_whitespace() || c == OUTPUT || "'\"`\\$(){}<>|&;".contains(c)
}

/// `command` with each `${...}` that a word split could cut apart, such as
/// `${X:+--exclude "$X"}`, as one unread word.
fn with_expansions_as_words(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut copied = 0;
    for (body, quoted) in expansions(command) {
        if command[body.clone()].contains(is_word_syntax) {
            out.push_str(&command[copied..body.start - "${".len()]);
            push_output(&mut out, &command[body.clone()], !quoted);
            copied = body.end + "}".len();
        }
    }
    out.push_str(&command[copied..]);
    out
}

/// Where the body of each outermost `${...}` in `command` stands, and whether
/// quotes cover it.
fn expansions(command: &str) -> Vec<(Range<usize>, bool)> {
    let mut found = Vec::new();
    let mut quotes = guard::ShellQuoteStack::default();
    let mut at = 0;
    while let Some(c) = command[at..].chars().next() {
        if !quotes.suppresses_expansion() && command[at..].starts_with("${") {
            if let Some(guard::ExpansionEnd::Closed(end)) = guard::expansion_end(command, at) {
                found.push((at + 2..end, quotes.is_literal()));
                quotes.reset_dollar();
                at = end + 1;
                continue;
            }
        }
        if !quotes.step(c) {
            break;
        }
        at += c.len_utf8();
    }
    found
}

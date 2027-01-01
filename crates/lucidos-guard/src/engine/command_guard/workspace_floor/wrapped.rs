//! A command that a function gets as its arguments, as in `run() { "$@"; }`.

use super::arguments::{self, View};
use super::loops;
use super::passed::Passed;
use super::variables::Variables;
use super::words;
use crate::engine::command_guard as guard;
use std::sync::LazyLock;

/// Where the shell splits an unquoted argument.
const BREAKS: [char; 3] = [' ', '\t', '\n'];

/// A command with its arguments written out.
pub(super) struct Spelled {
    pub(super) text: String,
    /// False when the guard guessed which argument starts the command.
    pub(super) certain: bool,
}

/// True when `command`, whose references are renamed, runs an argument as a
/// command, or as a part of the text of an `eval`.
pub(super) fn runs_arguments(command: &str, bang_is_clobber: bool) -> bool {
    if !arguments::is_internal(command) {
        return false;
    }
    let words = super::floor_argv(&words::with_unread_as_words(command), bang_is_clobber);
    let refs: Vec<_> = words.iter().map(|word| word.text.as_str()).collect();
    guard::head_candidates(&refs, guard::LookupPolicy::KeepLookups)
        .iter()
        .any(|(head, args)| {
            let whole = refs[refs.len() - args.len() - 1];
            arguments::is_internal(whole)
                || head == "eval" && args.iter().any(|arg| arguments::is_internal(arg))
        })
}

/// `command` with the arguments of `view` written out, once per way to read
/// them. An argument the guard cannot read stays a reference, for which
/// `variables` gets a value. True when some readings were left out, since they
/// pass `room` bytes, which they take from it.
pub(super) fn spelled_out(
    command: &str,
    view: &View,
    variables: &mut Variables,
    room: &mut usize,
) -> (Vec<Spelled>, bool) {
    let mut found: Vec<Spelled> = Vec::new();
    let mut cut = false;
    for (start, certain) in view.command_starts() {
        for splits in [true, false] {
            let cost = loops::text_cost(command) + view.cost_from(start);
            let Some(left) = room.checked_sub(cost) else {
                return (found, true);
            };
            *room = left;
            let mut speller = Speller {
                view,
                start,
                splits,
                variables,
                depends_on_shell: false,
                cut: false,
            };
            let text = speller.spelled(command);
            let depends_on_shell = speller.depends_on_shell;
            cut |= speller.cut;
            found.push(Spelled { text, certain });
            if !depends_on_shell {
                break;
            }
        }
    }
    (found, cut)
}

/// How a reference passes the arguments it names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Quoting {
    /// Each as one word.
    Each,
    /// All as one word.
    Joined,
    /// Outside quotes.
    None,
}

/// A part of the text of an argument.
enum Piece<'t> {
    Text(&'t str),
    /// A reference or a command output, and whether it stood in quotes.
    Unread(&'t str, bool),
}

struct Speller<'a> {
    view: &'a View,
    /// The index of the argument that `$1` names.
    start: usize,
    /// Whether the shell splits an unquoted argument into words.
    splits: bool,
    variables: &'a mut Variables,
    /// True once a shell that splits reads another command than one that does not.
    depends_on_shell: bool,
    cut: bool,
}

impl Speller<'_> {
    fn spelled(&mut self, command: &str) -> String {
        let mut quotes = guard::ShellQuoteStack::default();
        let mut out = String::with_capacity(command.len());
        let mut at = 0;
        while let Some(c) = command[at..].chars().next() {
            let in_double = matches!(quotes.top(), Some(guard::QuoteFrame::Double));
            let expands = !quotes.suppresses_expansion() && !quotes.has_pending_dollar();
            if c == '$' && expands && (in_double || !quotes.is_literal()) {
                if let Some((words, length)) = self.reference(&command[at..], in_double) {
                    at += length;
                    quotes.reset_dollar();
                    let fills_quotes = in_double
                        && out.ends_with('"')
                        && !out.ends_with("\\\"")
                        && command[at..].starts_with('"');
                    if fills_quotes {
                        out.pop();
                        out.push_str(&words);
                        quotes.step('"');
                        at += 1;
                    } else if in_double {
                        out.push('"');
                        out.push_str(&words);
                        out.push('"');
                    } else {
                        out.push_str(&words);
                    }
                    continue;
                }
            }
            if !quotes.step(c) {
                out.push_str(&command[at..]);
                break;
            }
            out.push(c);
            at += c.len_utf8();
        }
        out
    }

    /// The words that the reference at the start of `text` passes, and how long
    /// it is. `None` when the guard cannot tell which arguments it names.
    fn reference(&mut self, text: &str, in_double: bool) -> Option<(String, usize)> {
        let list = self.view.list_name();
        let subscript = text.strip_prefix("${")?.strip_prefix(list.as_str())?;
        let body = &subscript[..subscript.find('}')?];
        let length = "${}".len() + list.len() + body.len();
        let quoting = match body {
            _ if !in_double => Quoting::None,
            "[*]" => Quoting::Joined,
            _ => Quoting::Each,
        };
        let view = self.view;
        let passed = view.from(self.start);
        if matches!(body, "[@]" | "[*]") {
            return Some((self.words(self.start, passed, quoting), length));
        }
        let rest_from = body.strip_prefix("[@]:");
        let number = rest_from.or_else(|| body.strip_prefix('_'))?;
        let number = number.strip_suffix("[0]").unwrap_or(number);
        let index = number.parse::<usize>().ok()?.checked_sub(1)?;
        let before = &passed[..index.min(passed.len())];
        if before.iter().any(|a| a.may_vanish || a.many) {
            return None;
        }
        if rest_from.is_some() {
            let first = self.start + before.len();
            return Some((self.words(first, &passed[before.len()..], quoting), length));
        }
        let words = match passed.get(index) {
            Some(argument) if argument.may_vanish => return None,
            Some(_) => self.words(self.start + index, &passed[index..=index], quoting),
            None if in_double => "''".to_string(),
            None => String::new(),
        };
        Some((words, length))
    }

    /// `passed` as shell words, where the first is the argument `first`.
    fn words(&mut self, first: usize, passed: &[Passed], quoting: Quoting) -> String {
        let mut words: Vec<String> = Vec::new();
        for (at, argument) in passed.iter().enumerate() {
            let mut word = String::new();
            for (n, piece) in pieces(&argument.text).into_iter().enumerate() {
                match piece {
                    Piece::Text(text) if quoting == Quoting::None => {
                        self.depends_on_shell |= text.contains(BREAKS);
                        for (index, part) in text.split(BREAKS).enumerate() {
                            if index > 0 && self.splits {
                                words.push(std::mem::take(&mut word));
                            } else if index > 0 {
                                word.push_str("' '");
                            }
                            push_text(&mut word, part, argument.many);
                        }
                    }
                    Piece::Text(text) => push_text(&mut word, text, argument.many),
                    Piece::Unread(text, quoted) => {
                        let reference = self.unread(text, (first + at, n));
                        let quote = if quoted { "\"" } else { "" };
                        word.push_str(&format!("{quote}{reference}{quote}"));
                    }
                }
            }
            if word.is_empty() && quoting != Quoting::None {
                word.push_str("''");
            }
            words.push(word);
        }
        words.retain(|word| !word.is_empty());
        words.join(if quoting == Quoting::Joined {
            "' '"
        } else {
            " "
        })
    }

    /// A reference that reads as `text` where the command is read. A variable
    /// the function sets itself is another than the one the caller named.
    fn unread(&mut self, text: &str, place: (usize, usize)) -> String {
        let is_same = arguments::is_internal(text)
            || super::VARIABLE.captures(text).is_some_and(|found| {
                found[0].len() == text.len()
                    && self
                        .variables
                        .get(super::variable_name(&found), false)
                        .is_none()
            });
        if is_same {
            return text.to_string();
        }
        let name = self.view.piece_name(place);
        let value = words::stored_value(text);
        self.cut |= self
            .variables
            .bind(&name, value, None, super::MAX_FILL_BYTES);
        format!("${{{name}}}")
    }
}

/// Appends `text` so that the shell reads it as it is. A file pattern that may
/// match stays outside the quotes.
fn push_text(word: &mut String, text: &str, may_match: bool) {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_-./~:,@%+".contains(c);
    if text.chars().all(is_plain) {
        return word.push_str(text);
    }
    let mut open = false;
    for c in text.chars() {
        let is_bare = c == '\'' || may_match && matches!(c, '*' | '?' | '[' | ']');
        if is_bare == open {
            word.push('\'');
            open = !open;
        }
        if c == '\'' {
            word.push('\\');
        }
        word.push(if c == words::LITERAL_DOLLAR { '$' } else { c });
    }
    if open {
        word.push('\'');
    }
}

/// The parts of the text of an argument.
fn pieces(text: &str) -> Vec<Piece<'_>> {
    static UNREAD: LazyLock<regex::Regex> = LazyLock::new(|| {
        let (output, split) = (words::OUTPUT, words::SPLIT_REFERENCE);
        let reference = words::REFERENCE;
        regex::Regex::new(&format!(
            "{output}[^{output}]*{output}|{split}?(?:{reference})"
        ))
        .unwrap()
    });
    let mut pieces = Vec::new();
    let mut copied = 0;
    for found in UNREAD.find_iter(text) {
        if found.start() > copied {
            pieces.push(Piece::Text(&text[copied..found.start()]));
        }
        let whole = found.as_str();
        let plain = whole.trim_start_matches(words::SPLIT_REFERENCE);
        let splits = plain.len() < whole.len()
            || whole
                .trim_start_matches(words::OUTPUT)
                .starts_with(words::SPLITS);
        pieces.push(Piece::Unread(plain, !splits));
        copied = found.end();
    }
    if copied < text.len() {
        pieces.push(Piece::Text(&text[copied..]));
    }
    pieces
}

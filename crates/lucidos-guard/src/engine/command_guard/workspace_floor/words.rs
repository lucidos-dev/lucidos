//! Shell words as the floor reads them: the parts it cannot read, and the
//! variables it fills in.

use super::variables::{Value, Variables};
use crate::engine::command_guard as guard;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

/// Wraps the text of a `$(...)`, a backtick run or a `${...}` that holds more
/// than a name, so it stays inside one word.
pub(in crate::engine::command_guard) const OUTPUT: char = '\u{1e}';
/// Separates the words inside that run.
pub(super) const OUTPUT_BREAK: char = '\u{1f}';
/// Starts a run outside quotes, which the shell may split into words.
pub(super) const SPLITS: char = '\u{1d}';
/// Comes before a `$` outside quotes, whose value the shell may split.
pub(super) const SPLIT_REFERENCE: char = '\u{1c}';
/// Replaces a space, tab or line end in a stored value that the shell splits.
pub(super) const FIELD_BREAK: char = '\u{1a}';
/// Stands for a `$` the shell keeps as text, inside single quotes or after a
/// backslash, so no fill reads it as a variable.
pub(super) const LITERAL_DOLLAR: char = '\u{19}';

/// An unread run that stands for one file name, or part of one. An empty run
/// also ends a cut fill.
pub(super) const ANY_NAME: &str = "\u{1e}\u{1e}";
/// An unread run that may stand for any path at all.
pub(super) const ANY_PATH: &str = "\u{1e}\u{18}\u{1e}";
/// What an unread run holds when it is [`ANY_PATH`].
const PATH_MARK: char = '\u{18}';

/// How many lists deep a list may name before the reading is cut. A list set
/// from itself goes one deeper each time.
pub(super) const MAX_LIST_DEPTH: usize = 64;

/// `command` with each `$` the shell never expands as [`LITERAL_DOLLAR`].
/// [`stored_value`] turns it back into the `$` the shell stores.
pub(super) fn with_literal_dollars(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut quotes = guard::ShellQuoteStack::default();
    for (at, c) in command.char_indices() {
        let literal = c == '$' && quotes.suppresses_expansion();
        let escaped = c == '$' && quotes.escaped;
        if !quotes.step(c) {
            out.push_str(&command[at..]);
            break;
        }
        if escaped {
            // Inside double quotes a backslash before any other character
            // stays, so it goes with the `$` it escaped.
            out.pop();
        }
        out.push(if literal { LITERAL_DOLLAR } else { c });
    }
    out
}

/// `command` with a split mark before each `$` the shell expands outside
/// quotes. A word can mix quoted and unquoted parts, so each reference
/// carries its own quoting.
pub(super) fn with_split_references(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut quotes = guard::ShellQuoteStack::default();
    let mut in_output = false;
    for (at, c) in command.char_indices() {
        in_output ^= c == OUTPUT;
        if c == '$' && !in_output && !quotes.is_literal() {
            out.push(SPLIT_REFERENCE);
        }
        if !quotes.step(c) {
            out.push_str(&command[at..]);
            break;
        }
        out.push(c);
    }
    out
}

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

/// `path` with each unread part, a reference no fill read included, as one
/// [`OUTPUT`]. A command's own text is no part of the path, so its `*` or `[`
/// is no file pattern. A `$HOME` that starts the path stays.
pub(super) fn with_unread_marked(path: &str) -> String {
    static UNFILLED: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(REFERENCE).unwrap());
    let home = super::VARIABLE
        .captures(path)
        .filter(|caps| is_leading_home(path, caps))
        .map_or(0, |caps| caps[0].len());
    let (home, rest) = path.split_at(home);
    let mark = OUTPUT.to_string();
    let parts: Vec<_> = rest
        .split(OUTPUT)
        .step_by(2)
        .map(|part| UNFILLED.replace_all(part, mark.as_str()))
        .collect();
    format!("{home}{}", parts.join(&mark))
}

/// True when `text` holds the text of a command, and not only runs that stand
/// for a name or a path.
pub(super) fn holds_output(text: &str) -> bool {
    let is_mark = |c| c == PATH_MARK;
    text.split(OUTPUT)
        .skip(1)
        .step_by(2)
        .any(|run| !run.trim_matches(is_mark).is_empty())
}

/// True when `text` holds a run that may be any path.
pub(super) fn may_be_any_path(text: &str) -> bool {
    text.contains(PATH_MARK)
}

/// `text` with each reference outside an unread run as [`ANY_NAME`].
pub(super) fn with_references_unread(text: &str) -> String {
    static ANY_REFERENCE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(REFERENCE).unwrap());
    let parts = text.split(OUTPUT).enumerate().map(|(index, part)| {
        if index % 2 == 0 {
            ANY_REFERENCE.replace_all(part, ANY_NAME)
        } else {
            Cow::Borrowed(part)
        }
    });
    parts.collect::<Vec<_>>().join(&OUTPUT.to_string())
}

/// `command` with `_` for each byte of a `$(...)`, a `<(...)`, a backtick run
/// and a `${...}` that a word split could cut apart. So each word stands at
/// the bytes it has in `command`.
pub(super) fn with_expansions_masked(command: &str) -> String {
    replace_split_expansions(&with_substitutions_masked(command), |masked, body, _| {
        masked.push_str(&"_".repeat("${}".len() + body.len()));
    })
}

/// `command` with `_` for each byte of a `$(...)`, a `<(...)` and a backtick
/// run.
fn with_substitutions_masked(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    for span in guard::substitution_spans(command) {
        if span.splices || !span.quoted {
            out.push_str(&command[out.len()..span.whole.start]);
            out.push_str(&"_".repeat(span.whole.len()));
        }
    }
    out.push_str(&command[out.len()..]);
    out
}

/// Where the body of each `${...}` that `command` itself expands stands, and
/// whether quotes cover it. The text of a `$(...)` is a command of its own, so
/// none in it counts.
pub(super) fn own_expansions(command: &str) -> Vec<(Range<usize>, bool)> {
    expansions(&with_substitutions_masked(command))
}

fn is_word_syntax(c: char) -> bool {
    c.is_whitespace() || c == OUTPUT || "'\"`\\$(){}<>|&;".contains(c)
}

/// `command` with each `${...}` that a word split could cut apart, such as
/// `${X:+--exclude "$X"}`, as one unread word.
fn with_expansions_as_words(command: &str) -> String {
    replace_split_expansions(command, |out, body, quoted| push_output(out, body, !quoted))
}

/// `command` with what `replace` pushes for each `${...}` that a word split
/// could cut apart. It gets the text between the braces, and whether quotes
/// cover it.
fn replace_split_expansions(
    command: &str,
    mut replace: impl FnMut(&mut String, &str, bool),
) -> String {
    let mut out = String::with_capacity(command.len());
    let mut copied = 0;
    for (body, quoted) in expansions(command) {
        if command[body.clone()].contains(is_word_syntax) {
            out.push_str(&command[copied..body.start - "${".len()]);
            replace(&mut out, &command[body.clone()], quoted);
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

/// Each word a shell may read in `filled`: all of it, and each field a
/// splitting shell makes of it.
pub(super) fn split_readings(filled: &str) -> Vec<String> {
    let mut readings = vec![filled.replace(FIELD_BREAK, " ")];
    if filled.contains(FIELD_BREAK) {
        let fields = filled.split(FIELD_BREAK).filter(|field| !field.is_empty());
        readings.extend(fields.map(String::from));
    }
    readings
}

/// A variable value as the shell stores it: assignment never splits words, so
/// no run in it carries the split mark.
pub(super) fn stored_value(filled: &str) -> String {
    let text = filled.replace([SPLITS, SPLIT_REFERENCE], "");
    text.replace(LITERAL_DOLLAR, "$")
}

/// A list word as the shell stores it. Its unquoted references split there,
/// so it keeps their field breaks and split marks.
pub(super) fn stored_list_word(filled: &str) -> String {
    filled.replace(LITERAL_DOLLAR, "$")
}

/// `text` as the shell stores it, with each variable in it filled. `cut` turns
/// true when the fill reached `room`.
pub(super) fn filled_for_storage(
    text: &str,
    variables: &Variables,
    with_added: bool,
    room: usize,
    list_word: bool,
    cut: &mut bool,
) -> String {
    let fill = fill_variables(text, variables, with_added, room, list_word);
    *cut |= fill.cut;
    if list_word {
        stored_list_word(&fill.text)
    } else {
        stored_value(&fill.text)
    }
}

/// `text` with each variable filled, read where the shell uses it.
pub(super) struct Fill {
    pub(super) text: String,
    /// True when every variable and command output in it has known text.
    pub(super) known: bool,
    /// True when some of its text came from a `+=`, which may not have run.
    pub(super) added: bool,
    /// True when the fill reached its limit, so the scan is incomplete.
    pub(super) cut: bool,
}

/// `text` with every variable the command sets filled in, with the text of
/// each `+=` when `with_added`.
/// INVARIANT: Each stored value was filled when the shell assigned it, so a
/// list is the only value a fill leaves unknown. A stored value splits only
/// where `splits` holds and the reference is marked.
/// A cut fill ends in an unread run, so it stays unknown. It holds at most
/// `limit` bytes, or the run alone when `limit` cannot hold it.
pub(super) fn fill_variables(
    text: &str,
    variables: &Variables,
    with_added: bool,
    limit: usize,
    splits: bool,
) -> Fill {
    let (text, split_at) = without_split_references(text);
    let text = text.as_str();
    let mut known = holds_no_unread_syntax(text);
    let mut added = false;
    let mut filled = Filled {
        text: String::new(),
        capacity: limit.saturating_sub(CUT_MARK_BYTES),
    };
    let mut copied = 0;
    // The text between two filled variables. A reference that stays unfilled
    // keeps its split mark, so a later reading still knows its quoting.
    let push_plain = |filled: &mut Filled, from: usize, to: usize| {
        let first = split_at.partition_point(|at| *at < from);
        let marked = split_at[first..]
            .iter()
            .take_while(|at| splits && **at < to);
        let mut from = from;
        for at in marked {
            if !filled.push(&text[from..*at]) || !filled.push(&SPLIT_REFERENCE.to_string()) {
                return false;
            }
            from = *at;
        }
        filled.push(&text[from..to])
    };
    for caps in super::VARIABLE.captures_iter(text) {
        let whole = caps.get(0).unwrap();
        let name = super::variable_name(&caps);
        let Some(Value::Text(value)) = variables.get(name, with_added) else {
            known &= variables.get(name, with_added).is_none() && is_leading_home(text, &caps);
            continue;
        };
        added |= with_added && variables.is_added_to(name);
        let pushed = push_plain(&mut filled, copied, whole.start())
            && filled.push_stored(
                value,
                splits && split_at.binary_search(&whole.start()).is_ok(),
            );
        if !pushed {
            return filled.cut();
        }
        known &= holds_no_unread_syntax(value)
            && super::VARIABLE
                .captures_iter(value)
                .all(|caps| is_leading_home(value, &caps));
        copied = whole.end();
    }
    if !push_plain(&mut filled, copied, text.len()) {
        return filled.cut();
    }
    Fill {
        text: filled.text,
        known,
        added,
        cut: false,
    }
}

/// `text` without its split marks, and where each marked `$` now starts.
fn without_split_references(text: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(text.len());
    let mut split_at = Vec::new();
    for part in text.split_inclusive(SPLIT_REFERENCE) {
        match part.strip_suffix(SPLIT_REFERENCE) {
            Some(part) => {
                out.push_str(part);
                split_at.push(out.len());
            }
            None => out.push_str(part),
        }
    }
    (out, split_at)
}

/// True when `text` has no syntax but its variables that the guard cannot read.
fn holds_no_unread_syntax(text: &str) -> bool {
    !super::VARIABLE
        .replace_all(text, "")
        .contains(['$', '`', OUTPUT])
}

/// True for a `$HOME` that starts `text` as a whole path part. The shell
/// fills it even when the command never set it.
fn is_leading_home(text: &str, caps: &regex::Captures<'_>) -> bool {
    let whole = caps.get(0).unwrap();
    let rest = &text[whole.end()..];
    super::variable_name(caps) == "HOME"
        && whole.start() == 0
        && (rest.is_empty() || rest.starts_with('/'))
}

pub(super) const CUT_MARK_BYTES: usize = ANY_NAME.len();

/// The text a fill has written so far. Content stays within `capacity`, so
/// the cut mark fits within the limit whenever the limit holds the mark.
struct Filled {
    text: String,
    capacity: usize,
}

impl Filled {
    /// Appends `part` if it fits, and otherwise what fits, and returns false.
    fn push(&mut self, part: &str) -> bool {
        let room = self.capacity.saturating_sub(self.text.len());
        if part.len() <= room {
            self.text.push_str(part);
            return true;
        }
        let mut end = room;
        while !part.is_char_boundary(end) {
            end -= 1;
        }
        self.text.push_str(&part[..end]);
        false
    }

    /// Appends a stored value. Where the use site splits, each output run is
    /// marked to split and each field separator becomes a [`FIELD_BREAK`].
    fn push_stored(&mut self, value: &str, splits: bool) -> bool {
        if !splits {
            return self.push(value);
        }
        for (index, part) in value.split(OUTPUT).enumerate() {
            let opens = index % 2 == 1;
            let part = if opens {
                Cow::Borrowed(part)
            } else {
                Cow::Owned(part.replace([' ', '\t', '\n'], &FIELD_BREAK.to_string()))
            };
            let fits = (index == 0 || self.push(&OUTPUT.to_string()))
                && (!opens || self.push(&SPLITS.to_string()))
                && self.push(&part);
            if !fits {
                return false;
            }
        }
        true
    }

    fn cut(mut self) -> Fill {
        self.text.push_str(ANY_NAME);
        Fill {
            text: self.text,
            known: false,
            added: false,
            cut: true,
        }
    }
}

/// A `$` form whose value the shell puts in its place.
pub(super) const REFERENCE: &str = r"\$\{[^}]*\}|\$[A-Za-z_]\w*|\$[0-9@*#?!$-]";

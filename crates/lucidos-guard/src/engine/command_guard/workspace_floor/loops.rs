//! A `for` loop, read once per word of its list, and what a read costs.

use super::live_segments::LiveSegment;
use super::variables::{Value, Variables};
use super::{arguments, rsync, words};
use crate::engine::command_guard as guard;

/// The most text the loops, calls and later scripts of one scan may read.
pub(super) const MAX_LOOP_BYTES: usize = 8 * super::MAX_FILL_BYTES;
/// What one more read of a segment costs on top of its text.
const SEGMENT_BYTES: usize = 256;

/// The variable of a loop and the words of its list, before any is filled.
pub(super) struct Header {
    pub(super) name: String,
    words: Vec<guard::ShellWord>,
}

/// The loop that `command` opens, when it is a `for NAME in WORDS`. A
/// `for NAME` takes the words of the list `arguments`.
pub(super) fn header(
    command: &str,
    bang_is_clobber: bool,
    arguments: Option<&str>,
) -> Option<Header> {
    if !command.contains("for") {
        return None;
    }
    let marked = words::with_unread_as_words(&words::with_literal_dollars(command));
    let words = super::floor_argv(&words::with_split_references(&marked), bang_is_clobber);
    let at = words.iter().position(|word| keyword(word) == Some("for"))?;
    let opens = |word: &guard::ShellWord| {
        keyword(word).is_some_and(|word| guard::COMPOUND_OPENERS.contains(&word))
    };
    let is_command = at == 0 || opens(&words[at - 1]);
    let name = &words.get(at + 1)?.text;
    if !is_command || !guard::is_env_var_name(name) {
        return None;
    }
    let words = match words.get(at + 2) {
        Some(word) if word.text == "in" => words[at + 3..].to_vec(),
        Some(_) => return None,
        None => vec![guard::ShellWord {
            text: format!("${{{}[@]}}", arguments?),
            expands: true,
            quoted: true,
            ..guard::ShellWord::default()
        }],
    };
    Some(Header {
        name: name.clone(),
        words,
    })
}

/// `word` as a shell keyword, without the `(` glued to it.
fn keyword(word: &guard::ShellWord) -> Option<&str> {
    (!word.quoted).then(|| match word.text.trim_start_matches('(') {
        "" => word.text.as_str(),
        text => text,
    })
}

/// The rounds of one loop.
pub(super) struct Rounds {
    pub(super) name: String,
    pub(super) values: Vec<Round>,
    /// True when some values were left out, as [`Header::values`] says.
    pub(super) cut: bool,
    pub(super) empties_are_sure: bool,
    pub(super) is_quoted: bool,
    /// True when the shell surely runs the body once or more.
    pub(super) surely: bool,
}

/// What the variable holds in one round.
#[derive(Clone)]
pub(super) struct Round {
    pub(super) value: String,
    /// The value where each uncertain assignment ran, if that differs.
    pub(super) added: Option<String>,
}

impl Header {
    pub(super) fn rounds(self, variables: &Variables, room: usize) -> Rounds {
        let (values, cut) = self.values(variables, room);
        Rounds {
            values,
            cut,
            empties_are_sure: self.empties_are_sure(variables),
            is_quoted: self.is_quoted(),
            surely: self
                .words
                .iter()
                .any(|word| surely_gives_round(word, variables)),
            name: self.name,
        }
    }

    /// Each value the variable takes, and whether some were left out because
    /// they pass `room` bytes. bash splits an unquoted variable and zsh does
    /// not, so both readings count.
    fn values(&self, variables: &Variables, mut room: usize) -> (Vec<Round>, bool) {
        let mut values = Vec::new();
        for word in &self.words {
            let fill = words::fill_variables(&word.text, variables, false, room, true);
            if fill.cut {
                return (values, true);
            }
            let unmarked = fill.text.replace(words::SPLIT_REFERENCE, "");
            let name = rsync::list_name(&unmarked);
            let list = name.and_then(|name| variables.get(name, false));
            let with_added = name.and_then(|name| variables.get(name, true));
            let is_empty = |list: &Value| matches!(list, Value::List(words) if words.is_empty());
            if list.is_none() && with_added.is_some_and(is_empty) {
                // The words a skipped `set` gave, or no round at all.
                values.push(Round {
                    value: words::ANY_NAME.to_string(),
                    added: None,
                });
                continue;
            }
            let texts = match list {
                Some(Value::List(list_words)) => list_words
                    .iter()
                    .flat_map(|word| words::split_readings(&word.text))
                    .collect(),
                _ => words::split_readings(&fill.text),
            };
            // An unquoted word that turns out empty gives no round.
            let mut added = ((list.is_none() || texts.len() == 1) && variables.any_added_to())
                .then(|| words::fill_variables(&word.text, variables, true, room, true))
                .filter(|fill| fill.added)
                .map(|fill| fill.text.replace(words::SPLIT_REFERENCE, ""))
                .map(|text| words::stored_value(&words::split_readings(&text).swap_remove(0)))
                .filter(|added| word.quoted || !added.is_empty());
            if added.is_none() && names_doubted_list(&word.text, variables) {
                added = Some(words::ANY_PATH.to_string());
            }
            // The older values keep each empty text apart from the others.
            let gives_none =
                |text: &String| text.is_empty() && !word.quoted && variables.follows_older();
            for text in texts.into_iter().filter(|text| !gives_none(text)) {
                let value = words::stored_value(&text);
                let added = added.take().filter(|added| *added != value);
                let held = text.len() + added.as_ref().map_or(0, String::len);
                let Some(left) = room.checked_sub(held) else {
                    return (values, true);
                };
                room = left;
                values.push(Round { value, added });
            }
        }
        (values, false)
    }
}

impl Header {
    /// True when the variable is empty only where an argument is.
    fn empties_are_sure(&self, variables: &Variables) -> bool {
        self.words.iter().all(|word| {
            let text = word.text.replace(words::SPLIT_REFERENCE, "");
            let list = rsync::list_name(&text).and_then(|name| variables.get(name, false));
            match list {
                Some(Value::List(list)) => {
                    arguments::is_internal(&text) || list.iter().all(|word| !word.text.is_empty())
                }
                _ => variables.has_only_empty_arguments(&text),
            }
        })
    }

    /// True when each word of the list surely gives a round, also an empty one.
    fn is_quoted(&self) -> bool {
        self.words.iter().all(|word| word.quoted)
    }
}

/// True when the list word `word` is one word or more, whatever the guard cannot
/// read holds.
fn surely_gives_round(word: &guard::ShellWord, variables: &Variables) -> bool {
    if !word.expands {
        return true;
    }
    let text = word.text.replace(words::SPLIT_REFERENCE, "");
    if let Some(name) = rsync::list_name(&text) {
        return match variables.get(name, false) {
            Some(Value::List(list)) => !list.is_empty() && !variables.is_added_to(name),
            Some(Value::Text(text)) => word.quoted || !text.trim().is_empty(),
            None => false,
        };
    }
    if word.quoted {
        return !["$@", "$*", "[@]", "[*]", "{@", "{*"]
            .iter()
            .any(|all| text.contains(all));
    }
    let fill = words::fill_variables(&text, variables, false, super::MAX_READ_BYTES, false);
    fill.known && !fill.text.trim().is_empty()
}

/// True when `text` names a list whose first word may be any path. A fill
/// leaves a list out, so it does not show that doubt.
fn names_doubted_list(text: &str, variables: &Variables) -> bool {
    let is_doubted = |name| {
        let value = variables.get(name, true);
        value.is_some_and(|value| matches!(value, Value::List(_)) && value.may_start_any_path())
    };
    let text = text.replace(words::SPLIT_REFERENCE, "");
    let mut named = super::VARIABLE.captures_iter(&text);
    rsync::list_name(&text).is_some_and(is_doubted)
        || named.any(|found| is_doubted(super::variable_name(&found)))
}

/// What one read of `body` costs.
pub(super) fn cost(body: &[LiveSegment]) -> usize {
    let input = |input: &super::Input| match input {
        super::Input::Shell(body) | super::Input::Python(body) | super::Input::Uncertain(body) => {
            body.len()
        }
        super::Input::Data { body, .. } => body.len(),
    };
    body.iter()
        .map(|s| text_cost(&s.text) + s.inputs.iter().map(input).sum::<usize>())
        .sum()
}

/// What one read of `text` costs.
pub(super) fn text_cost(text: &str) -> usize {
    SEGMENT_BYTES + text.len()
}

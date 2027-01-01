//! The text a `${…}` with a default or a changed value may stand for. The shell
//! works that text out when it runs, so the floor can only guess.

use super::changes::{Change, Changed};
use super::conditions::Runs;
use super::variables::{Value, Variables, UNSET_HOME};
use super::words;
use crate::engine::command_guard as guard;
use std::borrow::Cow;
use std::path::Path;
use std::sync::LazyLock;

/// The most text the guesses of one scan hold.
pub(super) const MAX_GUESS_BYTES: usize = 4 * super::MAX_FILL_BYTES;
/// What one guess costs on top of its text.
const GUESS_BYTES: usize = 64;
/// How deep one default may hold another before the reading is cut.
const MAX_DEFAULT_DEPTH: usize = 8;
/// Starts the name of each guess. The `µ` keeps it apart from a shell name.
const NAME: &str = "guessµ";

/// What a variable may hold where the shell reads it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Holds {
    unset: bool,
    empty: bool,
    text: bool,
}

impl Holds {
    pub(super) const ANYTHING: Holds = Holds {
        unset: true,
        empty: true,
        text: true,
    };
    pub(super) const UNSET: Holds = Holds {
        unset: true,
        empty: false,
        text: false,
    };
    pub(super) const TEXT: Holds = Holds {
        unset: false,
        empty: false,
        text: true,
    };

    pub(super) fn of(value: &Value) -> Self {
        let text = match value {
            Value::Text(text) => text,
            Value::List(words) => match words.first() {
                Some(word) => &word.text,
                None => return Holds::UNSET,
            },
        };
        let marked = words::with_unread_marked(text);
        if marked.contains(|c| c != words::OUTPUT) {
            return Holds::TEXT;
        }
        Holds {
            unset: matches!(value, Value::List(_)),
            empty: true,
            text: !marked.is_empty(),
        }
    }

    pub(super) fn or(self, other: Self) -> Self {
        Holds {
            unset: self.unset || other.unset,
            empty: self.empty || other.empty,
            text: self.text || other.text,
        }
    }
}

impl Default for Holds {
    fn default() -> Self {
        Holds::ANYTHING
    }
}

/// The text one `${…}` may stand for.
#[derive(Clone)]
pub(super) struct Guess {
    pub(super) value: Value,
    /// The same with the text of each `+=`, when that differs.
    pub(super) added: Option<Value>,
    /// True when the shell may also pass nothing for it.
    may_vanish: bool,
}

impl Guess {
    fn text(text: String) -> Self {
        Guess {
            value: Value::Text(text),
            added: None,
            may_vanish: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.added.is_none() && self.value.as_text().is_some_and(str::is_empty)
    }
}

/// The guess that `name` stands for.
pub(super) fn named<'g>(name: &str, guesses: &'g [Guess]) -> Option<&'g Guess> {
    let number = name.strip_prefix(NAME)?;
    guesses.get(number.parse::<usize>().ok()?)
}

/// True when `text` is one reference that the command itself gives an empty
/// text, as in `${SUDO:-}`. Outside quotes the shell then passes no word.
pub(super) fn may_vanish(text: &str, variables: &Variables) -> bool {
    static EMPTY_DEFAULT: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^\$\{\w+:?[-=]\}$").unwrap());
    let name = text.strip_prefix("${").and_then(|t| t.strip_suffix('}'));
    let guess = name.and_then(|name| named(name, variables.guesses()));
    guess.map_or_else(|| EMPTY_DEFAULT.is_match(text), |guess| guess.may_vanish)
}

/// A `${…}` with a default, or with a text that replaces the value.
struct WithDefault<'t> {
    name: &'t str,
    subscript: &'t str,
    /// True for the forms with `:`, which read an empty value as an unset one.
    counts_empty: bool,
    operator: &'t str,
    word: &'t str,
}

impl<'t> WithDefault<'t> {
    fn in_body(body: &'t str) -> Option<Self> {
        static FORM: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"(?s)^([A-Za-z_]\w*|\d+|[@*])(\[[^\]]*\])?(:?)([-=+])(.*)$").unwrap()
        });
        let found = FORM.captures(body)?;
        let part = |n| found.get(n).map_or("", |part| part.as_str());
        Some(WithDefault {
            name: part(1),
            subscript: part(2),
            counts_empty: !part(3).is_empty(),
            operator: part(4),
            word: part(5),
        })
    }

    fn holds(&self, variables: &Variables) -> Holds {
        match self.subscript {
            "" | "[@]" | "[*]" => variables.holds(self.name),
            _ => Holds::ANYTHING,
        }
    }
}

/// True when `command` holds a form that [`replaced`] follows.
pub(super) fn any_in(command: &str) -> bool {
    command.contains("${")
        && words::own_expansions(command).into_iter().any(|(body, _)| {
            let body = &command[body];
            WithDefault::in_body(body).is_some() || Changed::in_body(body).is_some()
        })
}

/// A command with its guesses in place.
pub(super) struct Replaced<'t> {
    pub(super) text: Cow<'t, str>,
    /// True when some guess passed the room left, so it stays unread.
    pub(super) cut: bool,
}

/// `command` with a made-up name in each `${…}` that has a word the shell may
/// use, or a value the guard can change. `variables` keeps the text behind that
/// name, so quoting and splitting work as for any variable. The texts take
/// their bytes from `room`. `runs` tells how surely the shell runs `command`.
pub(super) fn replaced<'t>(
    command: &'t str,
    variables: &mut Variables,
    home: Option<&Path>,
    runs: Runs,
    room: &mut usize,
) -> Replaced<'t> {
    let mut guesser = Guesser {
        variables,
        home,
        runs,
        room,
        cut: false,
    };
    let text = guesser.replaced(command, 0);
    Replaced {
        text,
        cut: guesser.cut,
    }
}

struct Guesser<'a> {
    variables: &'a mut Variables,
    home: Option<&'a Path>,
    runs: Runs,
    room: &'a mut usize,
    cut: bool,
}

impl Guesser<'_> {
    fn replaced<'t>(&mut self, command: &'t str, depth: usize) -> Cow<'t, str> {
        if !command.contains("${") {
            return Cow::Borrowed(command);
        }
        if depth > MAX_DEFAULT_DEPTH {
            self.cut = true;
            return Cow::Borrowed(command);
        }
        let mut out = String::with_capacity(command.len());
        let mut copied = 0;
        for (body, quoted) in words::own_expansions(command) {
            let text = &command[body.clone()];
            let numbers = match WithDefault::in_body(text) {
                Some(form) => self.default_of(&form, depth).into_iter().collect(),
                None => self.changed(text, depth),
            };
            if !numbers.is_empty() {
                // Each word of a list becomes a word of its own.
                let names = numbers.iter().map(|number| format!("{NAME}{number}"));
                let names: Vec<_> = names.collect();
                out.push_str(&command[copied..body.start]);
                out.push_str(&names.join(if quoted { "}\" \"${" } else { "} ${" }));
                copied = body.end;
            }
        }
        if copied == 0 {
            return Cow::Borrowed(command);
        }
        out.push_str(&command[copied..]);
        Cow::Owned(out)
    }

    /// The number of the guess for the word of `form`. `None` when the shell
    /// never uses that word, or when it has no text.
    fn default_of(&mut self, form: &WithDefault<'_>, depth: usize) -> Option<usize> {
        let holds = form.holds(self.variables);
        let has_none = holds.unset || form.counts_empty && holds.empty;
        let has_some = holds.text || !form.counts_empty && holds.empty;
        let replaces = form.operator == "+";
        if !(if replaces { has_some } else { has_none }) {
            return None;
        }
        let word = self.replaced(form.word, depth + 1);
        let guess = self.text_of(&word, replaces && has_none);
        let guess = guess.filter(|guess| !guess.is_empty())?;
        if form.operator == "=" && form.subscript.is_empty() {
            let limit = super::MAX_FILL_BYTES;
            let variables = &mut *self.variables;
            self.cut |= variables.set_default(form.name, &guess, self.runs, limit);
        }
        Some(self.variables.add_guess(guess))
    }

    /// The number of the guess for each value the `${…}` with this `body`
    /// passes. Empty when the guard cannot read the value or the change.
    fn changed(&mut self, body: &str, depth: usize) -> Vec<usize> {
        let Some(Changed { name, change }) = Changed::in_body(body) else {
            return Vec::new();
        };
        let with = match change {
            Change::Replace { with, .. } => {
                let word = self.replaced(with, depth + 1);
                self.text_of(&word, false)
            }
            _ => Some(Guess::text(String::new())),
        };
        let with = with.and_then(|with| self.plain(with.value.as_text()?));
        let Some(with) = with else {
            return Vec::new();
        };
        let mut numbers = Vec::new();
        for value in self.values(name) {
            let Some(text) = self.plain(&value) else {
                continue;
            };
            let Some(text) = change.applied(&text, &with, self.room) else {
                self.cut = true;
                break;
            };
            if !text.is_empty() && self.charge(text.len()) {
                numbers.push(self.variables.add_guess(Guess::text(text)));
            }
        }
        numbers
    }

    /// Each text the variable `name` may hold, and each word when it is a list.
    fn values(&self, name: &str) -> Vec<String> {
        let mut values: Vec<String> = Vec::new();
        for with_added in [false, true] {
            let texts = match self.variables.get(name, with_added) {
                Some(Value::Text(text)) => vec![text.clone()],
                Some(Value::List(words)) => words
                    .iter()
                    .flat_map(|word| words::split_readings(&word.text))
                    .map(|text| words::stored_value(&text))
                    .collect(),
                None => Vec::new(),
            };
            if with_added && !self.variables.is_added_to(name) {
                break;
            }
            values.extend(texts);
        }
        values.dedup();
        values
    }

    /// `value` with the home folder spelled out. `None` when it holds a file
    /// pattern or a part the guard cannot read.
    fn plain(&self, value: &str) -> Option<String> {
        let home = self.home.map(|home| home.to_string_lossy());
        let mut text = Cow::Borrowed(value);
        if let Some(home) = home {
            if value == "~" || value.starts_with("~/") {
                text = Cow::Owned(value.replacen('~', &home, 1));
            }
            text = Cow::Owned(
                super::VARIABLE
                    .replace_all(
                        &text,
                        |found: &regex::Captures<'_>| match super::variable_name(found) {
                            "HOME" | UNSET_HOME => home.to_string(),
                            _ => found[0].to_string(),
                        },
                    )
                    .into_owned(),
            );
        }
        let is_plain = !text.contains(['$', '`', '*', '?', '[', words::OUTPUT]);
        is_plain.then(|| text.into_owned())
    }

    /// Takes the bytes of one guess from the room. False when they do not fit.
    fn charge(&mut self, bytes: usize) -> bool {
        let left = self.room.checked_sub(GUESS_BYTES + bytes);
        *self.room = left.unwrap_or(0);
        self.cut |= left.is_none();
        left.is_some()
    }

    /// `word` as the shell reads it. `None` when it passes the room left.
    fn text_of(&mut self, word: &str, may_vanish: bool) -> Option<Guess> {
        let marked = words::with_unread_as_words(&words::with_literal_dollars(word));
        let plain = if marked.contains(['\'', '"', '\\']) {
            let words = guard::shell_argv(&marked);
            let texts: Vec<_> = words.iter().map(|word| word.text.as_str()).collect();
            texts.join(" ")
        } else {
            marked
        };
        let mut cut = false;
        let limit = super::MAX_FILL_BYTES.min(*self.room);
        let (value, added) = self.variables.fill(
            &plain,
            false,
            limit,
            false,
            &mut |text, variables, with_added, room, list_word| {
                words::filled_for_storage(text, variables, with_added, room, list_word, &mut cut)
            },
        );
        self.cut |= cut;
        let bytes = value.len() + added.as_ref().map_or(0, String::len);
        self.charge(bytes).then(|| Guess {
            value: Value::Text(value),
            added: added.map(Value::Text),
            may_vanish,
        })
    }
}

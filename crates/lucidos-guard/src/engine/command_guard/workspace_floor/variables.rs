//! The shell variables a command sets, as the floor reads them.

use super::arguments;
use super::braces;
use super::conditions::Runs;
use super::given::Arguments;
use super::guesses::{self, Guess, Holds};
use super::words::{self, may_be_any_path, ANY_PATH, OUTPUT, SPLITS, SPLIT_REFERENCE};
use crate::engine::command_guard::{self as guard, ShellWord};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

#[path = "older.rs"]
pub(super) mod older;

/// The name [`Variables::freeze`] gives a `HOME` that no command set, whose
/// value the shell knows.
pub(super) const UNSET_HOME: &str = "HOMEµ";

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Value {
    Text(String),
    List(Vec<ShellWord>),
}

impl Value {
    /// The value after `+=` adds `more`. Text added to a list becomes one more
    /// word of it, as in zsh.
    fn joined_with(self, more: Value) -> Value {
        match (self, more) {
            (Value::Text(text), Value::Text(more)) => Value::Text(text + &more),
            (first, more) => {
                let mut words = first.into_words();
                words.extend(more.into_words());
                Value::List(words)
            }
        }
    }

    /// Both values in one, each as words of its own, so no option is lost.
    fn beside(self, other: Value) -> Value {
        match (self, other) {
            (Value::Text(text), Value::Text(other)) => Value::Text(format!("{text} {other}")),
            (first, other) => first.joined_with(other),
        }
    }

    /// The value with [`ANY_PATH`] beside it, once. INVARIANT: In a list the mark
    /// comes first, since `$NAME` passes only the first word in bash.
    fn or_any_path(self) -> Value {
        if self.may_start_any_path() {
            return self;
        }
        let mark = Value::Text(ANY_PATH.to_string());
        match self {
            Value::List(_) => mark.joined_with(self),
            Value::Text(_) => self.beside(mark),
        }
    }

    /// True when the text, or the first word of the list, may be any path.
    pub(super) fn may_start_any_path(&self) -> bool {
        match self {
            Value::Text(text) => may_be_any_path(text),
            Value::List(words) => words.first().is_some_and(|w| may_be_any_path(&w.text)),
        }
    }

    pub(super) fn as_text(&self) -> Option<&str> {
        match self {
            Value::Text(text) => Some(text),
            Value::List(_) => None,
        }
    }

    fn into_words(self) -> Vec<ShellWord> {
        match self {
            Value::List(words) => words,
            Value::Text(text) => vec![ShellWord {
                expands: text.contains(['$', '`']),
                quoted: true,
                text,
                ..ShellWord::default()
            }],
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Value::Text(text) => text.len(),
            Value::List(words) => words.iter().map(|word| word.text.len()).sum(),
        }
    }

    fn texts(&self) -> impl Iterator<Item = &str> {
        let (text, words) = match self {
            Value::Text(text) => (Some(text.as_str()), &[][..]),
            Value::List(words) => (None, &words[..]),
        };
        text.into_iter().chain(words.iter().map(|word| &*word.text))
    }

    /// Points each reference to `from` at `to`. True when one changed.
    fn rename(&mut self, from: &str, to: &str, which: Renamed) -> bool {
        let mut renamed = false;
        let mut rename = |text: &mut String| {
            if let Some(new) = with_references_renamed(text, from, to, which) {
                *text = new;
                renamed = true;
            }
        };
        match self {
            Value::Text(text) => rename(text),
            Value::List(words) => words.iter_mut().for_each(|word| rename(&mut word.text)),
        }
        renamed
    }
}

/// Which references to a variable get its new name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Renamed {
    All,
    /// Those that may pass only a part of the value, or other text.
    Modified,
}

/// `text` with each `$from`, `${from…` and `from[` as `to`, or `None` when it
/// names no `from`. Names are whole runs of letters, digits and `_`.
/// INVARIANT: The name that starts an unread run counts too. A value that kept
/// its own name there would be read inside itself without end.
fn with_references_renamed(text: &str, from: &str, to: &str, which: Renamed) -> Option<String> {
    if text.len() < from.len() || !text.contains(from) {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    let mut in_run = false;
    while at < text.len() {
        let Some(start) = text[at..].find(is_name_part).map(|found| at + found) else {
            break;
        };
        let end = text[start..]
            .find(|c| !is_name_part(c))
            .map_or(text.len(), |n| start + n);
        let (before, after) = (&text[..start], &text[end..]);
        in_run ^= text[at..start].matches(OUTPUT).count() % 2 == 1;
        let starts_run = in_run && before.trim_end_matches(SPLITS).ends_with(OUTPUT);
        let modified = starts_run
            || after.starts_with('[')
            || (before.ends_with("${") && !after.starts_with('}'));
        let references = modified
            || ["$", "${", "${#", "${!"]
                .iter()
                .any(|p| before.ends_with(p));
        if text[start..end] == *from && references && (modified || which == Renamed::All) {
            out.push_str(&text[copied..start]);
            out.push_str(to);
            copied = end;
        }
        at = end;
    }
    (copied > 0).then(|| out + &text[copied..])
}

/// INVARIANT: A `+=` may sit in a branch that does not run. So the value
/// without it stays, beside the value with it.
#[derive(Clone, Default, PartialEq, Eq)]
struct Variable {
    set: Option<Value>,
    added: Option<Value>,
    /// The index of each word in `set`, in order, when plain numbers placed
    /// them all. Empty for any other value.
    indexes: Vec<u64>,
    /// What it may hold, counting assignments the shell may have skipped.
    holds: Holds,
    /// A list whose `)` has not come yet, which [`older`] keeps here.
    open: Option<Box<OpenList>>,
}

impl Variable {
    fn values(&self) -> impl Iterator<Item = &Value> {
        [&self.set, &self.added].into_iter().flatten()
    }

    fn bytes(&self) -> usize {
        self.values().map(Value::bytes).sum()
    }

    fn is_only_unnamed(&self) -> bool {
        matches!(&self.set, Some(Value::Text(text)) if arguments::is_only_unnamed(text))
    }

    fn is_unset(&self) -> bool {
        self.set.is_none() && self.added.is_none()
    }

    fn is_indexed(&self) -> bool {
        !self.indexes.is_empty()
    }

    /// This list with the text of `new` as its word at `index`.
    fn with_word_at(self, index: u64, new: NewValue) -> Self {
        let mut words = self.set.map_or_else(Vec::new, Value::into_words);
        let mut indexes = self.indexes;
        let added_word = new
            .added
            .or_else(|| self.added.as_ref().map(|_| new.value.clone()));
        let added = added_word.map(|word| {
            let before = self.added.unwrap_or_else(|| Value::List(words.clone()));
            before.joined_with(word)
        });
        let at = indexes.binary_search(&index);
        for word in new.value.into_words() {
            match at {
                Ok(at) => words[at] = word,
                Err(at) => {
                    words.insert(at, word);
                    indexes.insert(at, index);
                }
            }
        }
        Variable {
            set: Some(Value::List(words)),
            added,
            indexes,
            holds: self.holds,
            open: None,
        }
    }

    fn rename(&mut self, from: &str, to: &str, which: Renamed) -> bool {
        let mut renamed = false;
        for value in [&mut self.set, &mut self.added].into_iter().flatten() {
            renamed |= value.rename(from, to, which);
        }
        renamed
    }
}

/// Where an assignment puts its value.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    /// In place of the old value.
    Whole,
    /// After the old value, as `+=` and `[${#NAME[@]}]=` do.
    End,
    /// At this index of a list.
    At(u64),
    /// At an index the guard cannot read, so it may replace any word.
    Unread,
}

impl Place {
    /// The place `subscript` names in the list `name`.
    fn of_subscript(subscript: &str, name: &str) -> Self {
        let text = subscript.replace(SPLIT_REFERENCE, "");
        if let Ok(index) = text.parse() {
            return Place::At(index);
        }
        let counts = |list: &str| text == format!("${{#{name}[{list}]}}");
        if counts("@") || counts("*") {
            Place::End
        } else {
            Place::Unread
        }
    }
}

/// The text inside the `[…]` that starts `text`, and the text after it.
/// Brackets inside it are read in pairs.
fn split_subscript(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    for (at, c) in text.char_indices() {
        match c {
            '[' => depth += 1,
            _ if depth == 0 => return None,
            ']' if depth == 1 => return Some((&text[1..at], &text[at + 1..])),
            ']' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The words of a list, each with its index.
/// `added_words` read each `+=` a word names as run.
#[derive(Clone, Default, PartialEq, Eq)]
struct ListWords {
    words: Vec<ShellWord>,
    added_words: Vec<ShellWord>,
    indexes: Vec<u64>,
    /// The index of the next word that names none.
    next: u64,
}

impl ListWords {
    fn put(&mut self, index: u64, word: ShellWord, added: ShellWord) {
        match self.indexes.binary_search(&index) {
            Ok(at) => {
                self.words[at] = word;
                self.added_words[at] = added;
            }
            Err(at) => {
                self.indexes.insert(at, index);
                self.words.insert(at, word);
                self.added_words.insert(at, added);
            }
        }
        self.next = index.saturating_add(1);
    }
}

/// A `NAME=(…` whose `)` has not come yet.
#[derive(Clone, PartialEq, Eq)]
struct OpenList {
    name: String,
    adds: bool,
    list: ListWords,
    /// True when `added_words` differ from `words`.
    differs: bool,
    /// True when a word names its own index.
    has_index: bool,
    /// True when one of those indexes cannot be read.
    has_unread_index: bool,
}

/// What [`Variables::read`] found.
#[derive(Default)]
pub(super) struct Assigned {
    /// True when a value did not fit, so its name now reads as unknown text.
    pub(super) overflowed: bool,
    /// True when a value has a form that only an extra reading follows.
    pub(super) needs_spelling: bool,
    /// Each name it set, with what that name may have held before.
    before: Vec<(String, Holds)>,
}

impl Assigned {
    pub(super) fn any(&self) -> bool {
        !self.before.is_empty()
    }
}

/// The value an assignment gives, as [`Variable`] holds it.
struct NewValue {
    value: Value,
    added: Option<Value>,
    indexes: Vec<u64>,
}

impl NewValue {
    fn text(value: String, added: Option<String>) -> Self {
        NewValue {
            value: Value::Text(value),
            added: added.map(Value::Text),
            indexes: Vec::new(),
        }
    }

    /// This value as a list of its own.
    fn into_word(self) -> Self {
        let list = |value: Value| Value::List(value.into_words());
        NewValue {
            value: list(self.value),
            added: self.added.map(list),
            indexes: self.indexes,
        }
    }
}

/// True when a command of these `words` only sets variables for the shell. A
/// `NAME=x make` and a `make NAME=x` set none. Nor may one whose redirect fails.
fn only_assigns(words: &[ShellWord]) -> bool {
    if older::redirect_may_fail(words) {
        return false;
    }
    let texts = words.iter().map(|w| (w.text.as_str(), w.redirect_at));
    let words = guard::without_redirects(texts, true);
    let command = words.iter().position(|(_, word)| !word.contains('='));
    command.is_none_or(|at| {
        let builtins = ["local", "declare", "typeset", "export", "readonly"];
        at == 0 && builtins.contains(&words[at].1)
    })
}

/// The name of the value that `name` had before a `$N` took its place.
fn before_unnamed(name: &str) -> String {
    format!("{name}µ-")
}

/// Turns the text of a value into the text the shell stores. It gets the
/// variables so far, whether each `+=` ran and the bytes it may fill. Last
/// comes whether the value is a list word, whose unquoted references split.
pub(super) type Store<'a> = dyn FnMut(&str, &Variables, bool, usize, bool) -> String + 'a;

#[derive(Clone, Default)]
pub(super) struct Variables {
    /// Whether to follow list indexes, and braces inside a list.
    spells: bool,
    by_name: HashMap<String, Variable>,
    /// Outlives one command: a segment may end at a line break in a list.
    open: Option<OpenList>,
    /// The bytes of every value in `by_name`.
    bytes: usize,
    /// The values [`Variables::freeze`] has kept, under names of their own.
    /// INVARIANT: They have their own limit, so a list that grows from itself
    /// never leaves a later variable unread.
    frozen: HashMap<String, Variable>,
    frozen_bytes: usize,
    /// How many names [`Variables::freeze`] has made.
    frozen_names: usize,
    /// Each name that some value may refer to, now or before.
    /// INVARIANT: Every value enters by [`Variables::put`], which notes them, so
    /// a name that is not here has no reference to give another name.
    referred_to: HashSet<String>,
    /// The names whose value, without any `+=`, is an argument that is empty.
    /// INVARIANT: No other value that names a folder may still be there, as
    /// after a branch that may be skipped. A delete of these is not read.
    empty_arguments: BTreeSet<String>,
    /// The text of each `${…}` that [`guesses`] replaced, by the number in the
    /// name it gave.
    guesses: Vec<Guess>,
    /// The arguments of the script these variables belong to.
    arguments: Option<Arguments>,
    /// The older values, in the one reading that follows them.
    older: Option<older::Older>,
}

impl Variables {
    pub(super) fn new(spells: bool) -> Self {
        Variables {
            spells,
            ..Variables::default()
        }
    }

    /// The value of `name`, with the text of each `+=` when `with_added`.
    pub(super) fn get(&self, name: &str, with_added: bool) -> Option<&Value> {
        if let Some(guess) = guesses::named(name, &self.guesses) {
            let added = guess.added.as_ref().filter(|_| with_added);
            return added.or(Some(&guess.value));
        }
        let variable = self.variable(name)?;
        let added = variable.added.as_ref().filter(|_| with_added);
        added.or(variable.set.as_ref())
    }

    pub(super) fn is_added_to(&self, name: &str) -> bool {
        match guesses::named(name, &self.guesses) {
            Some(guess) => guess.added.is_some(),
            None => self
                .variable(name)
                .is_some_and(|variable| variable.added.is_some()),
        }
    }

    fn variable(&self, name: &str) -> Option<&Variable> {
        self.by_name.get(name).or_else(|| self.frozen.get(name))
    }

    /// What `name` may hold. A `HOME` that no command set always has text.
    pub(super) fn holds(&self, name: &str) -> Holds {
        match self.variable(name) {
            Some(variable) => variable.holds,
            None if name == "HOME" => Holds::TEXT,
            None => Holds::ANYTHING,
        }
    }

    pub(super) fn guesses(&self) -> &[Guess] {
        &self.guesses
    }

    /// Keeps `guess` until [`Variables::forget_guesses`], and returns its
    /// number.
    pub(super) fn add_guess(&mut self, guess: Guess) -> usize {
        self.guesses.push(guess);
        self.guesses.len() - 1
    }

    /// Drops each guess but the first `count`.
    pub(super) fn forget_guesses(&mut self, count: usize) {
        self.guesses.truncate(count);
    }

    pub(super) fn is_set(&self, name: &str) -> bool {
        self.variable(name).is_some()
    }

    pub(super) fn any_set(&self) -> bool {
        !self.by_name.is_empty()
    }

    pub(super) fn any_added_to(&self) -> bool {
        self.by_name
            .values()
            .chain(self.frozen.values())
            .any(|variable| variable.added.is_some())
            || self.guesses.iter().any(|guess| guess.added.is_some())
    }

    /// Takes in each assignment in `words`, the words of one command. The
    /// stored values hold at most `limit` bytes together. `runs` tells how
    /// surely the shell runs this command, and in this shell.
    pub(super) fn read(
        &mut self,
        words: &[ShellWord],
        limit: usize,
        runs: Runs,
        store: &mut Store<'_>,
    ) -> Assigned {
        const DECLARES: [&str; 5] = ["export", "declare", "typeset", "local", "readonly"];
        let mut assigned = Assigned::default();
        // An assignment in front of a command holds for that command only.
        let declares = words
            .first()
            .is_some_and(|word| DECLARES.contains(&word.text.as_str()));
        let runs = match runs {
            Runs::Surely if !only_assigns(words) => Runs::Maybe,
            runs => runs,
        };
        let mut is_kept = runs == Runs::Surely;
        for word in words {
            if let Some(list) = self.open.take() {
                self.extend_list(list, word, 0, limit, store, &mut assigned);
                continue;
            }
            if let Some((name, place, value)) = indexed_assignment(&word.text) {
                assigned.needs_spelling = true;
                if self.spells {
                    let room = self.room(name, limit);
                    let (value, added) = self.fill(value, place == Place::End, room, false, store);
                    let word = NewValue::text(value, added).into_word();
                    assigned.before.push((name.to_string(), self.holds(name)));
                    assigned.overflowed |= self.assign(name, place, word, limit);
                }
                continue;
            }
            let Some((target, value)) = word.text.split_once('=') else {
                is_kept &= declares;
                continue;
            };
            let (name, adds) = match target.strip_suffix('+') {
                Some(name) => (name, true),
                None => (target, false),
            };
            if !is_name(name) {
                is_kept &= declares;
                continue;
            }
            let value_at = target.len() + 1;
            if word.opens_at == Some(value_at) {
                let list = OpenList {
                    name: name.to_string(),
                    adds,
                    list: ListWords::default(),
                    differs: false,
                    has_index: false,
                    has_unread_index: false,
                };
                self.extend_list(list, word, value_at + 1, limit, store, &mut assigned);
            } else {
                let place = if adds { Place::End } else { Place::Whole };
                assigned.before.push((name.to_string(), self.holds(name)));
                assigned.overflowed |= self.assign_text(name, place, value, limit, runs, store);
            }
        }
        if !is_kept {
            for (name, before) in &assigned.before {
                self.may_also_hold(name, *before);
            }
        }
        if let Some(at) = words.iter().position(|word| word.text == "unset") {
            for word in &words[at + 1..] {
                self.may_also_hold(&word.text, Holds::UNSET);
            }
        }
        assigned
    }

    /// Takes in `words`, assignments that surely hold for one shell. True as in
    /// [`Variables::bind`].
    pub(super) fn read_given(&mut self, words: &[ShellWord]) -> bool {
        let mut cut = false;
        let assigned = self.read(
            words,
            super::MAX_FILL_BYTES,
            Runs::Surely,
            &mut |value, variables, with_added, room, list_word| {
                words::filled_for_storage(value, variables, with_added, room, list_word, &mut cut)
            },
        );
        cut || assigned.overflowed
    }

    pub(super) fn arguments(&self) -> Option<Arguments> {
        self.arguments
    }

    pub(super) fn with_arguments(self, arguments: Option<Arguments>) -> Self {
        Variables { arguments, ..self }
    }

    /// Drops which arguments the shell has now, for a shell or a function that
    /// gets others.
    pub(super) fn forget_current_arguments(&mut self) {
        if self.by_name.contains_key(arguments::CURRENT) {
            self.note(arguments::CURRENT);
            let old = self.by_name.remove(arguments::CURRENT);
            self.bytes -= old.map_or(0, |old| old.bytes());
        }
    }

    pub(super) fn bytes(&self) -> usize {
        self.bytes + self.frozen_bytes
    }

    /// Takes each variable without a value here that `left` has one for. The
    /// text of an `eval` left those, starting from a copy of these. Unless it
    /// `surely` ran, they may also hold what they held. Returns their names.
    pub(super) fn take_new(&mut self, mut left: Self, surely: bool) -> BTreeSet<String> {
        let is_changed = |(name, variable): &(&String, &Variable)| {
            older::is_of_the_shell(name) && self.by_name.get(*name) != Some(*variable)
        };
        let changed = left.by_name.iter().filter(is_changed);
        let changed: BTreeSet<String> = changed.map(|(name, _)| name.clone()).collect();
        changed.iter().for_each(|name| left.detach(name));
        self.frozen = left.frozen;
        self.frozen_bytes = left.frozen_bytes;
        self.frozen_names = left.frozen_names;
        self.referred_to = left.referred_to;
        let mut taken = changed;
        taken.retain(|name| !self.by_name.contains_key(name));
        for name in &taken {
            let before = self.holds(name);
            if let Some(variable) = left.by_name.remove(name) {
                self.put(name, variable);
            }
            if !surely {
                self.may_also_hold(name, before);
            }
            if left.empty_arguments.contains(name) {
                self.empty_arguments.insert(name.clone());
            }
        }
        taken
    }

    /// Keeps what `name` holds now under the name `other` too. A `HOME` that no
    /// command set holds the folder `home`. True as in [`Variables::bind`].
    pub(super) fn keep_as(&mut self, name: &str, other: &str, home: Option<&Path>) -> bool {
        let Some(variable) = self.variable(name).cloned() else {
            return match home.filter(|_| name == "HOME") {
                Some(home) => self.bind_value(other, Value::Text(home.display().to_string()), true),
                None => false,
            };
        };
        if self.frozen_bytes + variable.bytes() > super::MAX_FILL_BYTES {
            return true;
        }
        self.frozen_bytes += variable.bytes();
        self.frozen.insert(other.to_string(), variable);
        false
    }

    fn may_also_hold(&mut self, name: &str, holds: Holds) {
        if let Some(variable) = self.by_name.get_mut(name) {
            variable.holds = variable.holds.or(holds);
        }
    }

    /// Sets `name` to the text of a `${name:=…}`. Unless it surely `runs`, it may
    /// also keep what it held. True as in [`Variables::bind`].
    pub(super) fn set_default(
        &mut self,
        name: &str,
        guess: &Guess,
        runs: Runs,
        limit: usize,
    ) -> bool {
        let before = self.holds(name);
        let value = NewValue {
            value: guess.value.clone(),
            added: guess.added.clone(),
            indexes: Vec::new(),
        };
        let overflowed = self.assign(name, Place::Whole, value, limit);
        if runs != Runs::Surely {
            self.may_also_hold(name, before);
        }
        overflowed
    }

    /// Adds `word` from byte `start` on to `list`, and closes it at its `)`.
    /// INVARIANT: A list word is filled when the shell assigns it, as a text
    /// value is. Only a list it names stays to read where the list is used.
    fn extend_list(
        &mut self,
        mut list: OpenList,
        word: &ShellWord,
        start: usize,
        limit: usize,
        store: &mut Store<'_>,
        assigned: &mut Assigned,
    ) {
        let closes_at = word
            .closers_at
            .filter(|at| *at >= start && word.text[*at..].contains(')'));
        let end = closes_at.unwrap_or(word.text.len());
        let text = &word.text[start..end];
        if word.quoted || !text.is_empty() {
            let index = subscript_of_list_word(text);
            let braces = word.braces.iter().filter(|at| (start..end).contains(at));
            let braces: Vec<usize> = braces.map(|at| at - start).collect();
            assigned.needs_spelling |= index.is_some() || !braces.is_empty();
            let mut part = ShellWord {
                text: text.to_string(),
                expands: word.expands,
                quoted: word.quoted,
                expands_bare: word.expands_bare,
                ..ShellWord::default()
            };
            let mut place = Place::End;
            let parts = match index {
                // The shell expands no brace in a word that names its index.
                Some((subscript, value)) if self.spells => {
                    place = Place::of_subscript(subscript, &list.name);
                    part.text = value.to_string();
                    vec![part]
                }
                None if self.spells => {
                    part.braces = braces;
                    braces::expanded_word(part)
                }
                _ => vec![part],
            };
            list.has_index |= place != Place::End;
            list.has_unread_index |= place == Place::Unread;
            for part in parts {
                self.extend_list_with(&mut list, &part, place, limit, store);
            }
        }
        if closes_at.is_none() {
            self.open = Some(list);
            return;
        }
        let ListWords {
            words,
            added_words,
            indexes,
            ..
        } = list.list;
        let place = if list.adds { Place::End } else { Place::Whole };
        let (words, added) = if list.has_unread_index && !list.adds {
            (Vec::new(), Some(added_words))
        } else {
            (words, list.differs.then_some(added_words))
        };
        let indexes = if list.has_index && !list.has_unread_index {
            indexes
        } else {
            Vec::new()
        };
        let value = NewValue {
            value: Value::List(words),
            added: added.map(Value::List),
            indexes,
        };
        let before = self.holds(&list.name);
        assigned.before.push((list.name.clone(), before));
        assigned.overflowed |= self.assign(&list.name, place, value, limit);
    }

    /// Fills `word` and puts it in `list` at `place`.
    fn extend_list_with(
        &self,
        list: &mut OpenList,
        word: &ShellWord,
        place: Place,
        limit: usize,
        store: &mut Store<'_>,
    ) {
        let (value, added) = if word.expands {
            let bytes =
                |words: &[ShellWord]| -> usize { words.iter().map(|word| word.text.len()).sum() };
            let added_held = if list.differs {
                bytes(&list.list.added_words)
            } else {
                0
            };
            let held = bytes(&list.list.words) + added_held;
            let room = self.room(&list.name, limit).saturating_sub(held);
            self.fill(&word.text, list.adds, room, true, store)
        } else {
            (word.text.clone(), None)
        };
        list.differs |= added.is_some();
        let stored = |text: String| ShellWord {
            expands: text.contains(['$', '`']),
            quoted: word.quoted,
            expands_bare: word.expands_bare,
            text,
            ..ShellWord::default()
        };
        let added = added.unwrap_or_else(|| value.clone());
        let index = match place {
            Place::At(index) => index,
            _ => list.list.next,
        };
        list.list.put(index, stored(value), stored(added));
    }

    /// INVARIANT: Each text value is filled when the shell assigns it, so a
    /// later assignment never changes what an earlier one captured.
    fn assign_text(
        &mut self,
        name: &str,
        place: Place,
        text: &str,
        limit: usize,
        runs: Runs,
        store: &mut Store<'_>,
    ) -> bool {
        let room = self.room(name, limit);
        let (value, added) = self.fill(text, place == Place::End, room, false, store);
        let added = added.map(Value::Text);
        let is_empty_argument = value.is_empty() && self.names_empty_argument(text)
            || arguments::names_only_empty(&value, self);
        if place == Place::Whole && is_empty_argument {
            return self.assign_empty_argument(name, added, runs, limit);
        }
        let new = NewValue {
            value: Value::Text(value),
            added,
            indexes: Vec::new(),
        };
        self.assign(name, place, new, limit)
    }

    /// Sets `name` to no text, from an empty argument, or to `added` where each
    /// `+=` ran. Unless this surely `runs`, an older value stays, and where it
    /// may run the new one stands beside it. Two such new ones are read as one
    /// value with [`ANY_PATH`] beside it, so a delete that uses it asks. True
    /// when the values did not fit in `limit`.
    fn assign_empty_argument(
        &mut self,
        name: &str,
        added: Option<Value>,
        runs: Runs,
        limit: usize,
    ) -> bool {
        let is_known_home = name == "HOME" && !self.by_name.contains_key(name);
        let kept = self.kept(name).filter(|_| runs != Runs::Surely).cloned();
        let Some(mut kept) = kept else {
            let empty = NewValue {
                value: Value::Text(String::new()),
                added,
                indexes: Vec::new(),
            };
            let overflowed = self.assign(name, Place::Whole, empty, limit);
            if runs == Runs::Surely || !is_known_home {
                self.empty_arguments.insert(name.to_string());
            }
            return overflowed;
        };
        if runs == Runs::Maybe {
            let is_text = |value: &Value| value.bytes() > 0;
            let known = [kept.added.take().filter(is_text), added];
            let known = known.into_iter().flatten().reduce(Value::beside);
            kept.added = Some(match known {
                None => Value::Text(String::new()),
                Some(known) => known.or_any_path(),
            });
            if kept.bytes() > self.room(name, limit) {
                return true;
            }
        }
        self.put(name, kept);
        false
    }

    /// Sets `name` to an empty argument in the list of a loop.
    pub(super) fn bind_empty_argument(&mut self, name: &str, runs: Runs, limit: usize) -> bool {
        self.assign_empty_argument(name, None, runs, limit)
    }

    /// The value of `name` that stays where a branch skips the next one, unless
    /// it is an empty argument. Where the definition of a function left a `$N`,
    /// it is the value before that.
    fn kept(&self, name: &str) -> Option<&Variable> {
        let variable = self.by_name.get(name)?;
        if variable.is_only_unnamed() {
            return self.by_name.get(&before_unnamed(name));
        }
        (!self.empty_arguments.contains(name)).then_some(variable)
    }

    fn put(&mut self, name: &str, variable: Variable) {
        self.note(name);
        let texts = variable.values().flat_map(Value::texts);
        for text in texts.filter(|text| text.contains(['$', '[', words::OUTPUT])) {
            let names = text.split(|c| !is_name_part(c)).filter(|n| !n.is_empty());
            self.referred_to.extend(names.map(String::from));
        }
        self.bytes += variable.bytes();
        let old = self.by_name.insert(name.to_string(), variable);
        self.bytes -= old.map_or(0, |old| old.bytes());
    }

    /// True when each variable in `text` that is empty holds an empty argument.
    pub(super) fn has_only_empty_arguments(&self, text: &str) -> bool {
        super::VARIABLE.captures_iter(text).all(|found| {
            let name = super::variable_name(&found);
            let is_empty =
                matches!(self.get(name, false), Some(Value::Text(text)) if text.is_empty());
            !is_empty || arguments::is_internal(name) || self.empty_arguments.contains(name)
        })
    }

    /// True when `text` surely fills to no text, since each variable it names
    /// holds an empty argument.
    pub(super) fn is_empty_argument(&self, text: &str) -> bool {
        let may_differ =
            |found: regex::Captures<'_>| self.is_added_to(super::variable_name(&found));
        self.names_empty_argument(text)
            && !super::VARIABLE.captures_iter(text).any(may_differ)
            && super::words::fill_variables(text, self, false, 0, false)
                .text
                .is_empty()
            || arguments::names_only_empty(text, self)
    }

    /// True when `text` names an argument, or only variables that hold an empty
    /// one. INVARIANT: The caller checks that the text it fills in is empty.
    pub(super) fn names_empty_argument(&self, text: &str) -> bool {
        let is_argument = |found: regex::Captures<'_>| {
            let name = super::variable_name(&found);
            arguments::is_internal(name) || self.empty_arguments.contains(name)
        };
        super::VARIABLE.is_match(text) && super::VARIABLE.captures_iter(text).all(is_argument)
    }

    /// Sets `name` to `value`, the text a loop gives it. True when it did not
    /// fit in `limit`, as in [`Variables::read`].
    pub(super) fn bind(
        &mut self,
        name: &str,
        value: String,
        added: Option<String>,
        limit: usize,
    ) -> bool {
        self.assign(name, Place::Whole, NewValue::text(value, added), limit)
    }

    /// Sets `name` to `value`. Unless `certain`, it counts like a `+=` that may
    /// not have run. True as in [`Variables::bind`].
    pub(super) fn bind_value(&mut self, name: &str, value: Value, certain: bool) -> bool {
        let place = if certain { Place::Whole } else { Place::Unread };
        let new = NewValue {
            value,
            added: None,
            indexes: Vec::new(),
        };
        self.assign(name, place, new, super::MAX_FILL_BYTES)
    }

    /// `text` as the shell stores it. A value that names a `+=` variable also
    /// keeps the reading where the `+=` ran, when that reading differs.
    pub(super) fn fill(
        &self,
        text: &str,
        adds: bool,
        room: usize,
        list_word: bool,
        store: &mut Store<'_>,
    ) -> (String, Option<String>) {
        let value = store(text, self, adds, room, list_word);
        let names_added = super::VARIABLE
            .captures_iter(text)
            .any(|found| self.is_added_to(super::variable_name(&found)));
        let added = (!adds && names_added)
            .then(|| store(text, self, true, room, list_word))
            .filter(|added| *added != value);
        (value, added)
    }

    /// The bytes `name` may hold once it is assigned again.
    fn room(&self, name: &str, limit: usize) -> usize {
        let held = self.bytes - self.by_name.get(name).map_or(0, Variable::bytes);
        limit.saturating_sub(held)
    }

    fn assign(&mut self, name: &str, place: Place, mut new: NewValue, limit: usize) -> bool {
        let overflowed = self.freeze(name, &mut new.value, &mut new.added, limit);
        self.note(name);
        let room = self.room(name, limit);
        if place == Place::Whole {
            self.empty_arguments.remove(name);
        }
        let old = self.by_name.remove(name).unwrap_or_default();
        self.bytes -= old.bytes();
        let held = old.holds;
        let mut variable = match place {
            Place::Whole => {
                let variable = Variable {
                    set: Some(new.value),
                    added: new.added,
                    indexes: new.indexes,
                    ..Variable::default()
                };
                if variable.is_only_unnamed() && old.set.is_some() && !old.is_only_unnamed() {
                    self.put(&before_unnamed(name), old);
                }
                variable
            }
            Place::At(index) if old.is_indexed() || old.is_unset() => old.with_word_at(index, new),
            // This reading keeps the value without a skipped `+=` apart.
            Place::End if self.older.is_some() => {
                let before = old.added.or(old.set);
                let value = new.added.unwrap_or(new.value);
                Variable {
                    set: Some(match before {
                        Some(before) => before.joined_with(value),
                        None => value,
                    }),
                    ..Variable::default()
                }
            }
            Place::End | Place::At(_) | Place::Unread => {
                let value = new.added.unwrap_or(new.value);
                let before = old.added.or_else(|| old.set.clone());
                let added = Some(match before {
                    Some(before) => before.joined_with(value),
                    None => value,
                });
                if place == Place::Unread && !old.indexes.is_empty() {
                    // The new word may have replaced any word in the list.
                    Variable {
                        added,
                        ..Variable::default()
                    }
                } else {
                    Variable {
                        set: old.set,
                        added,
                        indexes: old.indexes,
                        ..Variable::default()
                    }
                }
            }
        };
        if variable.bytes() > room {
            return true;
        }
        let before = (place != Place::Whole).then_some(held);
        let holds = variable.values().map(Holds::of).chain(before);
        variable.holds = holds.reduce(Holds::or).unwrap_or_default();
        self.put(name, variable);
        overflowed
    }

    /// Keeps the value of `name` under a new name for each other value that
    /// names it, and for `value` and `added`, which it is about to hold. True
    /// when the kept values pass `limit` bytes, so the new name reads as unknown.
    /// INVARIANT: The shell copies a named list when it assigns a value, and
    /// the floor reads the name only where the value is used. So a later
    /// assignment must never change the list an earlier value names.
    /// The new name holds a `µ`, which no shell name may hold.
    fn freeze(
        &mut self,
        name: &str,
        value: &mut Value,
        added: &mut Option<Value>,
        limit: usize,
    ) -> bool {
        let old = self.by_name.get(name).cloned();
        // The shell knows a `$HOME` that no command set, so it keeps its name.
        let (frozen, which) = if old.is_none() && name == "HOME" {
            (UNSET_HOME.to_string(), Renamed::Modified)
        } else {
            (format!("{name}µ{}", self.frozen_names), Renamed::All)
        };
        let mut renamed = value.rename(name, &frozen, which);
        if let Some(added) = added {
            renamed |= added.rename(name, &frozen, which);
        }
        if !self.referred_to.contains(name) && !renamed {
            return false;
        }
        for (other, variable) in &mut self.by_name {
            if other != name {
                let before = variable.bytes();
                renamed |= variable.rename(name, &frozen, which);
                self.bytes = self.bytes - before + variable.bytes();
            }
        }
        for variable in self.frozen.values_mut() {
            let before = variable.bytes();
            renamed |= variable.rename(name, &frozen, which);
            self.frozen_bytes = self.frozen_bytes - before + variable.bytes();
        }
        if let Some(older) = &mut self.older {
            renamed |= older.rename(name, &frozen, which);
        }
        if !renamed {
            return false;
        }
        self.frozen_names += 1;
        self.referred_to.insert(frozen.clone());
        if let Some(older) = &mut self.older {
            older.copy(name, &frozen);
        }
        let Some(old) = old else {
            return false;
        };
        if self.frozen_bytes + old.bytes() > limit {
            return true;
        }
        self.frozen_bytes += old.bytes();
        self.frozen.insert(frozen, old);
        false
    }
}

/// True for a character of a name, as the names the guard makes have too.
fn is_name_part(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_name(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The variable, the place and the value of a `NAME[index]=value`.
pub(super) fn indexed_assignment(word: &str) -> Option<(&str, Place, &str)> {
    let (name, rest) = word.split_at(word.find('[')?);
    let (subscript, rest) = split_subscript(rest).filter(|_| is_name(name))?;
    if let Some(value) = rest.strip_prefix("+=") {
        return Some((name, Place::Unread, value));
    }
    let value = rest.strip_prefix('=')?;
    Some((name, Place::of_subscript(subscript, name), value))
}

/// The subscript and the value of a list word such as `[0]=value`.
fn subscript_of_list_word(word: &str) -> Option<(&str, &str)> {
    let (subscript, rest) = split_subscript(word)?;
    let value = rest.strip_prefix("+=").or_else(|| rest.strip_prefix('='))?;
    Some((subscript, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_list_holds_both_readings_within_the_limit() {
        let limit = 1000;
        let command = format!("X+=y L=({}", "\"$X\" ".repeat(50));
        let words = crate::engine::command_guard::shell_argv(&command);
        let mut variables = Variables::default();
        let mut store =
            |text: &str, _: &Variables, with_added: bool, room: usize, list_word: bool| {
                if list_word && with_added {
                    "a".repeat(room)
                } else {
                    text.replace("$X", "")
                }
            };
        variables.read(&words, limit, Runs::Surely, &mut store);
        let open = variables.open.expect("the list has no `)` yet");
        let held: usize = open
            .list
            .added_words
            .iter()
            .map(|word| word.text.len())
            .sum();
        assert!(held <= 2 * limit, "the added reading holds {held} bytes");
    }
}

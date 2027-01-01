//! The arguments a command passes to a function, and the references to them in
//! the text of its body.

use super::outline::Outline;
use super::passed::{self, Passed};
use super::shifts::{self, Step};
use super::variables::{Value, Variables};
use super::words;
use crate::engine::command_guard as guard;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::LazyLock;

/// Starts the name of each variable that holds an argument. No name a shell
/// takes holds a `µ`, and no name that [`Variables`] makes holds two.
const PREFIX: &str = "_µµ";

/// The variable that holds which arguments a shell has now, once a `set` gave it
/// some. No shell name holds a `µ`.
pub(super) const CURRENT: &str = "argsµnow";

/// How many words of one `set` may be the first argument, before it counts as
/// any path.
const MAX_STARTS: usize = 10;

/// How many words after one that the guard cannot read may be names it takes, as
/// after a `-oo`.
const MAX_NAMES: usize = 3;

/// What one more argument costs on top of its text.
const ARGUMENT_BYTES: usize = 16;

/// The file pattern characters, each with its stand-in while quotes cover it.
const PATTERNS: [(char, char); 3] = [('*', '\u{14}'), ('?', '\u{15}'), ('[', '\u{16}')];

/// One reading of the arguments of a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Arguments {
    /// How many calls deep the body is, so a caller keeps names of its own. For
    /// those that a `set` gave, a number no other arguments have.
    depth: usize,
    passed: Vec<Passed>,
    /// False when a variable that a skipped branch may have emptied is one.
    empties_are_sure: bool,
}

/// A name that a command may call, with the words after it.
pub(super) struct Call {
    pub(super) name: String,
    words: Vec<guard::ShellWord>,
}

/// Each call that `command` may make.
pub(super) fn calls(command: &str, bang_is_clobber: bool) -> Vec<Call> {
    let text = super::with_process_substitutions_as_paths(&with_quoted_patterns_masked(command));
    let text = words::with_unread_as_words(&words::with_literal_dollars(&text));
    let words = super::floor_argv(&words::with_split_references(&text), bang_is_clobber);
    let refs: Vec<_> = words.iter().map(|word| word.text.as_str()).collect();
    guard::head_candidates(&refs, guard::LookupPolicy::KeepLookups)
        .into_iter()
        .map(|(name, args)| Call {
            name,
            words: words[words.len() - args.len()..].to_vec(),
        })
        .collect()
}

impl Call {
    /// Each reading of the arguments, with whether it is certain. bash splits an
    /// unquoted variable and zsh does not, and a `+=` may not have run. `None`
    /// when they pass `room` bytes, which they take from it.
    pub(super) fn readings(
        &self,
        depth: usize,
        variables: &Variables,
        room: &mut usize,
    ) -> Option<Vec<(Arguments, bool)>> {
        let mut readings: Vec<(Arguments, bool)> = Vec::new();
        let is_sure = |word: &guard::ShellWord| variables.has_only_empty_arguments(&word.text);
        let empties_are_sure = self.words.iter().all(is_sure);
        for with_added in [false, true] {
            if with_added && !variables.any_added_to() {
                continue;
            }
            for splits in [true, false] {
                let mut all = Vec::with_capacity(self.words.len());
                for word in &self.words {
                    let mut passed =
                        passed::function_arguments(word, variables, splits, with_added, room)?;
                    let bare = word.text.contains(words::SPLIT_REFERENCE);
                    let word_matches = holds_pattern(&word.text);
                    for argument in &mut passed {
                        argument.many |= word_matches || bare && holds_pattern(&argument.text);
                        argument.text = unmasked(&argument.text);
                    }
                    all.append(&mut passed);
                }
                let arguments = Arguments {
                    depth,
                    passed: all,
                    empties_are_sure,
                };
                if !readings.iter().any(|(known, _)| *known == arguments) {
                    readings.push((arguments, !with_added));
                }
            }
        }
        Some(readings)
    }

    /// This `set` with only the words after its options, and whether the first
    /// of them may be an option too. `None` when it gives no arguments.
    pub(super) fn given_by_set(mut self) -> Option<(Self, bool)> {
        let texts: Vec<_> = self.words.iter().map(|word| word.text.as_str()).collect();
        let first = shifts::first_argument(&texts)?;
        let ends_options = texts[first] == "--";
        self.words.drain(..first + usize::from(ends_options));
        Some((self, !ends_options))
    }
}

/// `command` with each file pattern character inside quotes masked, so what is
/// left may match several files.
fn with_quoted_patterns_masked(command: &str) -> String {
    let mut quotes = guard::ShellQuoteStack::default();
    let mut out = String::with_capacity(command.len());
    for (at, c) in command.char_indices() {
        let covered = quotes.is_literal() && !quotes.has_pending_dollar();
        let in_reference = matches!(quotes.top(), Some(guard::QuoteFrame::Brace));
        if !quotes.step(c) {
            out.push_str(&command[at..]);
            break;
        }
        let mask = PATTERNS.iter().find(|(pattern, _)| *pattern == c);
        out.push(match mask {
            Some((_, mask)) if covered && !in_reference => *mask,
            _ => c,
        });
    }
    out
}

fn unmasked(text: &str) -> String {
    PATTERNS.iter().fold(text.to_string(), |text, (c, mask)| {
        text.replace(*mask, &c.to_string())
    })
}

/// True when `text` holds a file pattern outside its references.
fn holds_pattern(text: &str) -> bool {
    words::with_unread_marked(text).contains(PATTERNS.map(|(pattern, _)| pattern))
}

fn cost_of(passed: &[Passed]) -> usize {
    let text = |argument: &Passed| ARGUMENT_BYTES + argument.text.len();
    passed.iter().map(text).sum()
}

/// Which argument a `$N` names.
enum Named {
    /// The one at this index.
    One(usize),
    Missing,
    /// None of those passed, but perhaps one that a `set` gave.
    MaybeMissing,
    /// One of those at these indexes.
    OneOf(Vec<usize>),
}

/// Whether an argument has text, as `${1:-word}` tests it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Content {
    Text,
    Empty,
    Missing,
    Unread,
}

/// How a `set` may take one of its words, before its options end.
enum SetWord {
    /// As the first argument.
    Argument,
    /// As the first argument, or as an option that fails, as in `"$O/x"`.
    ArgumentOrError,
    /// As an option, a `-` or a `--`. It holds nothing unread.
    Option,
    /// As any of these, or as several words, or none.
    Unread,
}

impl SetWord {
    fn of(word: &Passed) -> Self {
        let text = words::with_unread_marked(&words::stored_value(&word.text));
        let may_be_letter = |c: char| c == words::OUTPUT || c.is_ascii_alphanumeric();
        let may_be_option = match text.chars().next() {
            _ if word.may_vanish => true,
            Some('-' | '+') => true,
            Some(words::OUTPUT) if !word.many && !text.chars().all(may_be_letter) => {
                return Self::ArgumentOrError;
            }
            Some(words::OUTPUT) => true,
            Some(first) => word.many && holds_pattern(&first.to_string()),
            None => false,
        };
        if !may_be_option {
            Self::Argument
        } else if word.may_be_several() || text.contains(words::OUTPUT) {
            Self::Unread
        } else {
            Self::Option
        }
    }
}

impl Passed {
    /// True when it may stand for no argument, or for more than one.
    fn may_be_several(&self) -> bool {
        self.many || self.may_vanish
    }
}

impl Arguments {
    /// What one read of these costs.
    pub(super) fn cost(&self) -> usize {
        cost_of(&self.passed)
    }

    /// True when an empty word in the text they spell surely was one.
    pub(super) fn empties_are_sure(&self) -> bool {
        self.empties_are_sure
    }

    /// True when both pass the same text, whatever call they belong to.
    pub(super) fn pass_the_same(&self, other: &Self) -> bool {
        self.passed == other.passed
    }

    /// These under the number `depth`. A name that the script may set again gets
    /// a variable of its own in `variables`, which keeps the value of now. The
    /// other result is true when one did not fit.
    pub(super) fn kept_as(self, depth: usize, variables: &mut Variables) -> (Self, bool) {
        let mut cut = false;
        let passed = self
            .passed
            .into_iter()
            .enumerate()
            .map(|(index, argument)| {
                let mut n = 0;
                let text =
                    super::VARIABLE.replace_all(&argument.text, |found: &regex::Captures<'_>| {
                        if is_internal(&found[0]) {
                            return found[0].to_string();
                        }
                        n += 1;
                        let name = format!("{PREFIX}{depth}k{index}_{n}");
                        let value = found[0].to_string();
                        cut |= variables.bind(&name, value, None, super::MAX_FILL_BYTES);
                        format!("${{{name}}}")
                    });
                Passed {
                    text: text.into_owned(),
                    ..argument
                }
            });
        let kept = Self {
            depth,
            passed: passed.collect(),
            ..self
        };
        (kept, cut)
    }

    /// Any number of arguments, each of which may be any path.
    pub(super) fn of_any_path(depth: usize) -> Self {
        Self {
            depth,
            passed: vec![Passed {
                text: words::ANY_PATH.to_string(),
                many: true,
                may_vanish: true,
            }],
            empties_are_sure: false,
        }
    }

    /// True when the first of these may be an option of a `set`. A file pattern
    /// there counts as the first argument.
    pub(super) fn may_start_with_option(&self) -> bool {
        self.passed.first().is_none_or(|first| {
            !matches!(SetWord::of(first), SetWord::Argument)
                && !PATTERNS.iter().any(|(c, _)| first.text.starts_with(*c))
        })
    }

    /// What a `set` with these words may give the shell, and whether it may leave
    /// the arguments as they are. An argument that the guard cannot read may be
    /// an option, nothing, or the first of the new ones. As an option it may take
    /// the next words as names, or fail and leave the arguments as they are.
    pub(super) fn after_options(&self) -> (Vec<Self>, bool) {
        let count = self.passed.len();
        let mut may_keep = false;
        let mut starts = BTreeSet::new();
        let mut reached = BTreeSet::from([0]);
        while let Some(at) = reached.pop_first() {
            let Some(argument) = self.passed.get(at) else {
                may_keep = true;
                continue;
            };
            let text = argument.text.as_str();
            let (mut names, is_known) = match SetWord::of(argument) {
                SetWord::Argument => {
                    starts.insert(at);
                    continue;
                }
                SetWord::ArgumentOrError => {
                    may_keep = true;
                    starts.insert(at);
                    continue;
                }
                SetWord::Unread => {
                    may_keep = true;
                    if argument.may_be_several() || !text.starts_with(['-', '+']) {
                        starts.insert(at);
                    }
                    let next = self.passed[at + 1..].iter().take(MAX_NAMES);
                    let names = next.take_while(|a| shifts::may_be_name(&a.text)).count();
                    reached.extend(at + 1..=at + 1 + names);
                    continue;
                }
                SetWord::Option => match shifts::option(text) {
                    None if text == "--" => {
                        starts.insert(at + 1);
                        continue;
                    }
                    None => {
                        may_keep |= self.passed[at + 1..].iter().all(|a| a.may_vanish);
                        starts.extend((at + 1 < count).then_some(at + 1));
                        continue;
                    }
                    Some(shifts::SetOption::Array) => {
                        may_keep = true;
                        continue;
                    }
                    Some(shifts::SetOption::Known(names)) => (names, true),
                    Some(shifts::SetOption::Unsure(names)) => (names, false),
                },
            };
            may_keep |= !is_known;
            let mut next = at + 1;
            while let Some(name) = self.passed.get(next).filter(|_| names > 0) {
                may_keep |= !shifts::is_known_name(&name.text);
                if name.may_be_several() {
                    reached.insert(next);
                }
                next += 1;
                names -= 1;
            }
            reached.insert(next);
        }
        if starts.len() > MAX_STARTS {
            return (vec![Self::of_any_path(self.depth)], true);
        }
        let from = |at: usize| Self {
            passed: self.passed[at..].to_vec(),
            ..*self
        };
        (starts.into_iter().map(from).collect(), may_keep)
    }

    /// How many arguments these are at least.
    fn least(&self) -> usize {
        self.passed.iter().filter(|a| !a.may_vanish).count()
    }
}

/// The arguments as one place in the body sees them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct View {
    arguments: Rc<Arguments>,
    /// How many of the first a `shift` surely took away.
    shifted: usize,
    /// True when it may have taken away more.
    unsure: bool,
    /// True when a `set` may have given others. Such a view is unsure as well.
    may_be_others: bool,
}

impl View {
    pub(super) fn new(arguments: Rc<Arguments>) -> Self {
        Self {
            arguments,
            shifted: 0,
            unsure: false,
            may_be_others: false,
        }
    }

    pub(super) fn cost(&self) -> usize {
        self.arguments.cost()
    }

    pub(super) fn empties_are_sure(&self) -> bool {
        self.arguments.empties_are_sure
    }

    /// What `$#` is, when the guard knows it.
    pub(super) fn count(&self) -> Option<usize> {
        let passed = &self.arguments.passed;
        if passed.is_empty() && !self.may_be_others {
            return Some(0);
        }
        let is_sure = !self.unsure && !passed.iter().any(|a| a.may_vanish || a.many);
        passed.len().checked_sub(self.shifted).filter(|_| is_sure)
    }

    pub(super) fn unsure(self) -> Self {
        Self {
            unsure: true,
            ..self
        }
    }

    pub(super) fn maybe_replaced(self) -> Self {
        Self {
            may_be_others: true,
            ..self.unsure()
        }
    }

    /// The arguments after `step`. `None` when the guard knows none of them.
    pub(super) fn after(self, step: Step, is_sure: bool) -> Option<Self> {
        let count = match step {
            Step::Replace if is_sure => return None,
            Step::Replace => return Some(self.maybe_replaced()),
            Step::Shift(count) if is_sure && !self.unsure => count,
            _ => return Some(self.unsure()),
        };
        let shifted = self.shifted.saturating_add(count);
        if shifted > self.arguments.least() {
            return Some(self.unsure());
        }
        Some(Self { shifted, ..self })
    }

    /// The argument that `$number` names. A word that may pass any number of
    /// arguments moves each one after it.
    fn named(&self, number: usize) -> Named {
        let passed = &self.arguments.passed;
        let at = self.shifted.saturating_add(number - 1);
        // The first and last place the argument may take.
        let mut first = 0;
        let mut last = Some(0);
        let mut found = Vec::new();
        for (index, argument) in passed.iter().enumerate() {
            if !self.unsure && first == at && last == Some(at) && !argument.may_vanish {
                return Named::One(index);
            }
            last = last.filter(|_| !argument.many);
            let may_come_first = self.unsure || first <= at;
            if may_come_first && last.is_none_or(|last| at <= last) {
                found.push(index);
            }
            first += usize::from(!argument.may_vanish);
            last = last.map(|last| last + 1);
        }
        if found.is_empty() && self.may_be_others {
            Named::MaybeMissing
        } else if found.is_empty() {
            Named::Missing
        } else {
            Named::OneOf(found)
        }
    }

    /// The arguments that `$@` passes, and whether it surely passes them all.
    fn all(&self) -> (Vec<usize>, bool) {
        let passed = &self.arguments.passed;
        let before = &passed[..self.shifted.min(passed.len())];
        let is_sure = if passed.is_empty() {
            !self.may_be_others
        } else {
            !self.unsure && !before.iter().any(|a| a.may_vanish || a.many)
        };
        let first_many = passed.iter().position(|argument| argument.many);
        let first = self.shifted.min(first_many.unwrap_or(self.shifted));
        ((first..passed.len()).collect(), is_sure)
    }

    fn content(&self, number: usize) -> Content {
        match self.named(number) {
            Named::One(index) => content(&self.arguments.passed[index].text),
            Named::Missing => Content::Missing,
            Named::MaybeMissing | Named::OneOf(_) => Content::Unread,
        }
    }

    /// Whether `$@` has text.
    fn content_of_all(&self) -> Content {
        let (all, is_sure) = self.all();
        let has_text = |index: &usize| {
            let text = &self.arguments.passed[*index].text;
            content(text) == Content::Text
        };
        if all.is_empty() && !self.may_be_others {
            Content::Missing
        } else if is_sure && all.iter().any(has_text) {
            Content::Text
        } else {
            Content::Unread
        }
    }

    /// Each argument that may start the command which `"$@"` spells, by index,
    /// and whether it surely does. An argument that may be nothing leaves that
    /// place to the one after it.
    pub(super) fn command_starts(&self) -> Vec<(usize, bool)> {
        let (all, is_sure) = self.all();
        if !is_sure {
            return all.into_iter().map(|index| (index, false)).collect();
        }
        let passed = &self.arguments.passed;
        let mut starts = vec![(self.shifted.min(passed.len()), true)];
        let vanishing = passed.iter().enumerate().skip(self.shifted);
        let vanishing = vanishing.take_while(|(_, argument)| argument.may_vanish);
        starts.extend(vanishing.map(|(index, _)| (index + 1, false)));
        starts
    }

    /// True when [`View::command_starts`] holds a sure one.
    pub(super) fn surely_starts_command(&self) -> bool {
        self.all().1
    }

    /// The arguments from the one at index `start` on.
    pub(super) fn from(&self, start: usize) -> &[Passed] {
        &self.arguments.passed[start..]
    }

    pub(super) fn cost_from(&self, start: usize) -> usize {
        cost_of(self.from(start))
    }

    /// The variable for the part `n` of the argument at `index`.
    pub(super) fn piece_name(&self, (index, n): (usize, usize)) -> String {
        format!("{PREFIX}{}p{index}_{n}", self.arguments.depth)
    }

    /// The variable that holds them all.
    pub(super) fn list_name(&self) -> String {
        let depth = self.arguments.depth;
        match (self.shifted, self.unsure) {
            (shifted, _) if self.may_be_others => format!("{PREFIX}{depth}r{shifted}"),
            (0, false) => format!("{PREFIX}{depth}"),
            (shifted, false) => format!("{PREFIX}{depth}s{shifted}"),
            (shifted, true) => format!("{PREFIX}{depth}u{shifted}"),
        }
    }

    fn all_binding(&self) -> Binding {
        let (all, is_sure) = self.all();
        if is_sure {
            Binding::All(self.list_name(), all)
        } else {
            Binding::OneOf(self.list_name(), all)
        }
    }

    /// The reference to argument `number` without its last `}`, and what it
    /// needs in the variables.
    fn reference(&self, number: usize) -> (String, Binding) {
        let name = format!("{}_{number}", self.list_name());
        match self.named(number) {
            Named::One(index) => (format!("${{{name}"), Binding::Text(name, Some(index))),
            Named::Missing => (format!("${{{name}"), Binding::Text(name, None)),
            Named::MaybeMissing => (format!("${{{name}[0]"), Binding::MaybeEmpty(name)),
            Named::OneOf(found) => (format!("${{{name}[0]"), Binding::OneOf(name, found)),
        }
    }
}

impl Arguments {
    /// The value of the variable `binding` needs, and whether it is certain.
    fn value_of(&self, binding: &Binding) -> (Value, bool) {
        let word = |index: &usize| {
            let argument = &self.passed[*index];
            guard::ShellWord {
                expands: argument.text.contains(['$', '`']),
                quoted: !argument.may_vanish,
                text: words::stored_list_word(&argument.text),
                ..guard::ShellWord::default()
            }
        };
        match binding {
            Binding::Text(_, index) => {
                let text = index.map_or("", |index| self.passed[index].text.as_str());
                (Value::Text(words::stored_value(text)), true)
            }
            Binding::OneOf(_, found) => (Value::List(found.iter().map(word).collect()), false),
            Binding::MaybeEmpty(_) => {
                let empty = guard::ShellWord {
                    quoted: true,
                    ..guard::ShellWord::default()
                };
                (Value::List(vec![empty]), false)
            }
            Binding::All(_, all) => (Value::List(all.iter().map(word).collect()), true),
        }
    }

    /// What `binding` costs on top of the read of the body.
    fn binding_cost(&self, binding: &Binding) -> usize {
        let cost = |index: &usize| ARGUMENT_BYTES + self.passed[*index].text.len();
        match binding {
            Binding::Text(..) | Binding::MaybeEmpty(_) => 0,
            Binding::OneOf(_, found) | Binding::All(_, found) => found.iter().map(cost).sum(),
        }
    }
}

/// A variable that a reference to an argument needs.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Binding {
    /// The text of the argument at this index, or no text.
    Text(String, Option<usize>),
    /// One of the arguments at these indexes. INVARIANT: Its plain reading stays
    /// unread, so what this finds asks and never refuses.
    OneOf(String, Vec<usize>),
    /// No text, or text the guard cannot read. It asks as [`Binding::OneOf`] does.
    MaybeEmpty(String),
    /// The arguments at these indexes.
    All(String, Vec<usize>),
}

impl Binding {
    fn name(&self) -> &str {
        match self {
            Binding::Text(name, _)
            | Binding::OneOf(name, _)
            | Binding::MaybeEmpty(name)
            | Binding::All(name, _) => name,
        }
    }
}

/// Whether `text` surely holds more than what the guard cannot read.
fn content(text: &str) -> Content {
    let marked = words::with_unread_marked(&words::stored_value(text));
    if text.is_empty() {
        Content::Empty
    } else if marked.chars().all(|c| c == words::OUTPUT) {
        Content::Unread
    } else {
        Content::Text
    }
}

/// True when `body` holds a reference that an argument may fill.
pub(super) fn are_named_in(body: &str) -> bool {
    body.split('$').skip(1).any(|rest| {
        let rest = rest.strip_prefix('{').unwrap_or(rest);
        rest.starts_with(|c: char| c == '@' || c == '*' || matches!(c, '1'..='9'))
    }) || may_open_loop_without_list(body)
}

/// True when the command `text` may read the arguments, also by an `eval`.
pub(super) fn may_be_read_in(text: &str) -> bool {
    are_named_in(text) || ["$#", "${#", "eval"].iter().any(|part| text.contains(part))
}

/// True when `segment` may end in a `for NAME`, whose list is `"$@"`.
fn may_open_loop_without_list(segment: &str) -> bool {
    let mut words = segment.split_whitespace().rev().skip(1);
    words.next().is_some_and(|word| word.ends_with("for"))
}

/// `outline` with each reference to an argument renamed to a variable, which
/// `variables` gets. The script starts with the arguments of `start`. True when
/// the variables pass their limit, or `room` bytes, which they take from it.
/// INVARIANT: A function defined here has arguments of its own, so
/// its body stays as typed.
pub(super) fn fill(
    outline: Outline,
    start: &View,
    variables: &mut Variables,
    room: &mut usize,
) -> (Outline, bool) {
    let views = shifts::views(&outline, start);
    let mut segments = outline.segments;
    let mut bindings = BTreeSet::new();
    for (segment, view) in segments.iter_mut().zip(views) {
        if let Some(view) = &view {
            let mut renamer = Renamer {
                view,
                bindings: &mut bindings,
            };
            segment.text = renamer.renamed(&segment.text);
            if may_open_loop_without_list(&segment.text) {
                bindings.insert(view.all_binding());
            }
        }
        segment.arguments = view;
    }
    let mut cut = false;
    for binding in &bindings {
        match room.checked_sub(start.arguments.binding_cost(binding)) {
            Some(left) => *room = left,
            None => {
                cut = true;
                continue;
            }
        }
        let (value, surely) = start.arguments.value_of(binding);
        cut |= variables.bind_value(binding.name(), value, surely);
    }
    (Outline::new(segments), cut)
}

/// `text` with each reference to an argument of `view` renamed to a variable,
/// which `variables` gets. True when one did not fit.
pub(super) fn named(text: &str, view: &View, variables: &mut Variables) -> (String, bool) {
    let mut bindings = BTreeSet::new();
    let mut renamer = Renamer {
        view,
        bindings: &mut bindings,
    };
    let text = renamer.renamed(text);
    if may_open_loop_without_list(&text) {
        bindings.insert(view.all_binding());
    }
    let mut cut = false;
    for binding in bindings {
        if !variables.is_set(binding.name()) {
            let (value, surely) = view.arguments.value_of(&binding);
            cut |= variables.hold_argument(binding.name(), value, surely);
        }
    }
    (text, cut)
}

struct Replacement {
    text: String,
    /// How many bytes of the old text it stands for.
    replaces: usize,
    /// True when an operator and a `}` of the old text come after it.
    stays_open: bool,
}

struct Renamer<'a> {
    view: &'a View,
    bindings: &'a mut BTreeSet<Binding>,
}

impl Renamer<'_> {
    /// `text` with each reference to an argument renamed. What single quotes or
    /// a backslash keep as text stays.
    fn renamed(&mut self, text: &str) -> String {
        if !are_named_in(text) {
            return text.to_string();
        }
        let mut own_functions = guard::substitution_spans(text)
            .into_iter()
            .filter(|span| defines_function(&text[span.body.clone()]))
            .map(|span| span.whole)
            .peekable();
        let mut quotes = guard::ShellQuoteStack::default();
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        while let Some(c) = text[at..].chars().next() {
            while own_functions.next_if(|span| span.start < at).is_some() {}
            if let Some(span) = own_functions.next_if(|span| span.start == at) {
                out.push_str(&text[span.clone()]);
                quotes.reset_dollar();
                at = span.end;
                continue;
            }
            if c == '$' && !quotes.suppresses_expansion() && !quotes.has_pending_dollar() {
                let unquoted = !quotes.is_literal();
                if let Some(new) = self.reference(&text[at..], unquoted) {
                    out.push_str(&new.text);
                    let old = &text[at..at + new.replaces];
                    at += new.replaces;
                    if !new.stays_open {
                        quotes.reset_dollar();
                    } else if !old.chars().all(|c| quotes.step(c)) {
                        out.push_str(&text[at..]);
                        break;
                    }
                    continue;
                }
            }
            if !quotes.step(c) {
                out.push_str(&text[at..]);
                break;
            }
            out.push(c);
            at += c.len_utf8();
        }
        out
    }

    /// What replaces the reference that starts `text`.
    fn reference(&mut self, text: &str, unquoted: bool) -> Option<Replacement> {
        let whole = |text: String, replaces: usize| Replacement {
            text,
            replaces,
            stays_open: false,
        };
        let after = &text[1..];
        let Some(body) = after.strip_prefix('{') else {
            let name = after.chars().next()?;
            let new = self.start(&after[..name.len_utf8()], name)? + "}";
            return Some(whole(new, 1 + name.len_utf8()));
        };
        let first = body.chars().next()?;
        let digits = body.len() - body.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let name = &body[..digits.max(first.len_utf8())];
        let start = self.start(name, first)?;
        let operator = &body[name.len()..];
        if operator.starts_with('}') {
            return Some(whole(start + "}", "${}".len() + name.len()));
        }
        if operator.starts_with(is_no_operator) {
            return None;
        }
        let kept = Some(Replacement {
            text: start.clone(),
            replaces: "${".len() + name.len(),
            stays_open: true,
        });
        let Some(guard::ExpansionEnd::Closed(end)) = guard::expansion_end(text, 0) else {
            return kept;
        };
        let content = match name {
            "@" | "*" => self.view.content_of_all(),
            number => self.view.content(number.parse().ok()?),
        };
        let (test, counts_empty) = match operator.strip_prefix(':') {
            Some(test) => (test, true),
            None => (operator, false),
        };
        let has_value = match content {
            Content::Text => true,
            Content::Empty => !counts_empty,
            Content::Missing => false,
            Content::Unread => return kept,
        };
        match test.chars().next() {
            Some('-' | '=' | '?') if has_value => Some(whole(start + "}", end + 1)),
            Some('-' | '=') => {
                let word_at = "${".len() + name.len() + usize::from(counts_empty) + 1;
                let word = &text[word_at..end];
                if word.is_empty() && !matches!(name, "@" | "*") {
                    return Some(whole(start + "}", end + 1));
                }
                if !is_plain_default(word) {
                    return Some(whole(text[..=end].to_string(), end + 1));
                }
                let word = self.renamed(word);
                // A bare keyword would open or close a part of the script.
                let guarded = unquoted && word.chars().all(|c| c.is_ascii_alphabetic());
                let before = if guarded { "\"\"" } else { "" };
                Some(whole(format!("{before}{word}"), end + 1))
            }
            // The shell stops here, so nothing after it is a folder.
            Some('?') => Some(whole(text[..=end].to_string(), end + 1)),
            _ => kept,
        }
    }

    /// The start of the new reference to the argument `name`, up to where its
    /// `}` or its operator goes.
    fn start(&mut self, name: &str, first: char) -> Option<String> {
        if let '@' | '*' = first {
            let list = self.view.list_name();
            self.bindings.insert(self.view.all_binding());
            return Some(format!("${{{list}[{first}]"));
        }
        let number = name.parse().ok().filter(|number| *number > 0)?;
        let (start, binding) = self.view.reference(number);
        self.bindings.insert(binding);
        Some(start)
    }
}

/// True for a character that starts no operator after a name in `${...}`.
fn is_no_operator(c: char) -> bool {
    !":-=?%#/^,@~+".contains(c)
}

/// True when the shell reads the default `word` as one word of known shape:
/// text and plain variables.
fn is_plain_default(word: &str) -> bool {
    let text = super::VARIABLE.replace_all(word, "");
    let text = static_references(&text);
    !text.contains(|c: char| c.is_whitespace() || "'\"`\\$(){}<>|&;".contains(c))
}

/// `text` without its plain `$N` and `${N}`.
fn static_references(text: &str) -> String {
    static NUMBERED: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\$\{[0-9]+\}|\$[1-9]").unwrap());
    NUMBERED.replace_all(text, "").into_owned()
}

/// True when `text` only names arguments, as `$N`, `$*` or `${N%/}`, where no
/// call has given them yet.
pub(super) fn is_only_unnamed(text: &str) -> bool {
    static UNNAMED: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"^[\x1d-\x1f]*(?:\$(?:[1-9@*]|\{(?:[0-9]+|[@*])[^${}]*\})[\x1d-\x1f]*)+$",
        )
        .unwrap()
    });
    UNNAMED.is_match(text)
}

/// True when `text` only names arguments that are all empty, as a list or with
/// a part cut off.
pub(super) fn names_only_empty(text: &str, variables: &Variables) -> bool {
    static REFERENCE: LazyLock<regex::Regex> = LazyLock::new(|| {
        let name = format!(r"\$\{{({PREFIX}\w+)(?:\[[@*]\])?(?:[%#][^${{}}]*)?\}}");
        regex::Regex::new(&name).unwrap()
    });
    let is_empty = |found: regex::Captures<'_>| match variables.get(&found[1], false) {
        Some(Value::Text(text)) => text.is_empty(),
        // Two empty ones already give the space between them.
        Some(Value::List(list)) => list.len() < 2 && list.iter().all(|word| word.text.is_empty()),
        None => false,
    };
    let is_mark = |c: char| ('\u{1d}'..='\u{1f}').contains(&c);
    REFERENCE.is_match(text)
        && REFERENCE.captures_iter(text).all(is_empty)
        && REFERENCE.replace_all(text, "").chars().all(is_mark)
}

/// True when the script `text` may define a function.
fn defines_function(text: &str) -> bool {
    text.contains("function ")
        || text
            .split('(')
            .skip(1)
            .any(|rest| rest.trim_start().starts_with(')'))
}

/// True when `reference` names an argument.
pub(super) fn is_internal(reference: &str) -> bool {
    reference.contains(PREFIX)
}

static INTERNAL: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(&format!(r"\$\{{{PREFIX}[^}}]*\}}")).unwrap());

/// `text` with each internal name as `…`, for a card.
pub(super) fn without_names(text: &str) -> String {
    INTERNAL.replace_all(text, "…").into_owned()
}

/// `text` with each internal name kept as typed. An `eval` reads the text again
/// in the same shell, which still holds the arguments.
pub(super) fn with_names_kept(text: &str) -> Cow<'_, str> {
    if !is_internal(text) {
        return Cow::Borrowed(text);
    }
    let kept = |found: &regex::Captures<'_>| format!("{}{}", words::LITERAL_DOLLAR, &found[0][1..]);
    INTERNAL.replace_all(text, kept)
}

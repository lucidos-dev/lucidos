//! The arguments the shell passes to `rm`, `mv`, `trash` and `find` once it has
//! filled and split their words.

use super::variables::{Value, Variables, UNSET_HOME};
use super::words::{
    may_be_any_path, ANY_NAME, ANY_PATH, FIELD_BREAK, LITERAL_DOLLAR, MAX_LIST_DEPTH, OUTPUT,
    OUTPUT_BREAK, SPLITS, SPLIT_REFERENCE,
};
use crate::engine::command_guard as guard;
use std::cell::Cell;
use std::collections::{BTreeSet, HashSet};

/// The folders `command` may remove, each with whether it surely does and was
/// read in full. With `feeds_delete` its own arguments go to a delete.
/// `None` when the filled words pass `room` bytes, which they take from it.
///
/// INVARIANT: These folders only add to those that `destructive_operands`
/// reads, so a doubt found here never softens a refusal.
pub(super) fn folders(
    command: &str,
    bang_is_clobber: bool,
    feeds_delete: bool,
    variables: &Variables,
    room: &mut usize,
) -> Option<HashSet<(String, bool)>> {
    let command = super::with_process_substitutions_as_paths(command);
    let command = super::words::with_literal_dollars(&command);
    let command = super::words::with_unread_as_words(&command);
    let command = super::words::with_split_references(&command);
    let words = super::floor_argv(&command, bang_is_clobber);
    let texts: Vec<_> = words.iter().map(|word| word.text.as_str()).collect();
    let mut deletes = Vec::new();
    if let Some((head, args)) = super::removing_command(&texts) {
        deletes.push((Delete::Command(head), args.len()));
    }
    if feeds_delete {
        let heads = guard::head_candidates(&texts, guard::LookupPolicy::KeepLookups);
        deletes.push(match heads.iter().find(|(head, _)| head == "find") {
            Some((_, args)) => (Delete::FedByFind, args.len()),
            None => (Delete::Fed, words.len().saturating_sub(1)),
        });
    }
    let mut found = HashSet::new();
    let room = Cell::from_mut(room);
    for (delete, count) in deletes {
        let args = &words[words.len() - count..];
        if !args.iter().any(|arg| arg.text.contains(['$', OUTPUT])) {
            continue;
        }
        for with_added in [false, true] {
            if with_added && !variables.any_added_to() {
                continue;
            }
            // INVARIANT: bash splits an unquoted variable into words and zsh
            // does not. The guard cannot tell which runs, so both count.
            for splits in [true, false] {
                let shell = Shell {
                    variables,
                    with_added,
                    splits,
                    keeps_unsure: false,
                    reread: Reread::No,
                    room,
                };
                found.extend(delete.folders(&shell, &shell.arguments(args, true, 0)?)?);
            }
        }
    }
    Some(found)
}

/// One argument a function gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Passed {
    /// Its text, with each reference the guard cannot read as typed. A `$` that
    /// is text stays a [`LITERAL_DOLLAR`].
    pub(super) text: String,
    /// True when it may stand for several arguments.
    pub(super) many: bool,
    /// True when it may stand for none.
    pub(super) may_vanish: bool,
}

/// The arguments `word` passes to a function in one shell. `None` when their
/// text passes `room` bytes, which it takes from it.
pub(super) fn function_arguments(
    word: &guard::ShellWord,
    variables: &Variables,
    splits: bool,
    with_added: bool,
    room: &mut usize,
) -> Option<Vec<Passed>> {
    let shell = Shell {
        variables,
        with_added,
        splits,
        keeps_unsure: true,
        reread: Reread::No,
        room: Cell::from_mut(room),
    };
    let arguments = shell.arguments(std::slice::from_ref(word), true, 0)?;
    let passed = arguments.into_iter().map(|argument| Passed {
        text: argument.text(0).to_string(),
        many: argument.many,
        may_vanish: !argument.present,
    });
    Some(passed.collect())
}

/// How often [`readings`] reads the words: with and without each `+=`, and with
/// and without a split at spaces.
pub(super) const MAX_READINGS: usize = 4;

/// Whether a shell reads the filled words once more, as `eval` does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reread {
    Yes,
    No,
}

/// The arguments `words` pass in each reading, each list with whether all of
/// it was read in full. With [`Reread::Yes`] a `$` in a stored value is code,
/// so it stays. `None` when they pass `room` bytes, which they take from it.
pub(super) fn texts(
    words: &[guard::ShellWord],
    variables: &Variables,
    reread: Reread,
    room: &mut usize,
) -> Option<BTreeSet<(Vec<String>, bool)>> {
    let readings = readings(words, variables, reread, room)?.into_iter();
    let joined = readings.map(|args| {
        let certain = args.iter().all(|(_, certain)| *certain);
        (args.into_iter().map(|(text, _)| text).collect(), certain)
    });
    Some(joined.collect())
}

/// The arguments `words` pass in each reading, each with whether it was read in
/// full and surely stands at its place. `None` as in [`texts`].
pub(super) fn arguments(
    words: &[guard::ShellWord],
    variables: &Variables,
    room: &mut usize,
) -> Option<BTreeSet<Vec<(String, bool)>>> {
    readings(words, variables, Reread::No, room)
}

fn readings(
    words: &[guard::ShellWord],
    variables: &Variables,
    reread: Reread,
    room: &mut usize,
) -> Option<BTreeSet<Vec<(String, bool)>>> {
    let room = Cell::from_mut(room);
    let mut found = BTreeSet::new();
    for with_added in [false, true] {
        if with_added && !variables.any_added_to() {
            continue;
        }
        for splits in [true, false] {
            let shell = Shell {
                variables,
                with_added,
                splits,
                keeps_unsure: false,
                reread,
                room,
            };
            let args = shell.arguments(words, true, 0)?;
            for choice in 0..choices(&args) {
                shell.spend(args.iter().map(|arg| arg.text(choice).len()).sum())?;
                let mut in_place = true;
                let reading = args.iter().map(|arg| {
                    in_place &= arg.present;
                    (arg.text(choice).to_string(), arg.certain && in_place)
                });
                found.insert(reading.collect());
            }
        }
    }
    Some(found)
}

/// How many texts `args` may have together, at least one.
fn choices(args: &[Argument]) -> usize {
    args.iter().map(|arg| arg.texts.len()).max().unwrap_or(1)
}

/// What removes the folders among some arguments.
enum Delete {
    /// The command of this name, which gets the arguments itself.
    Command(String),
    /// A delete behind a pipe, which gets the paths this `find` prints.
    FedByFind,
    /// A delete behind a pipe, which gets the arguments themselves.
    Fed,
}

impl Delete {
    /// The folders removed for each text the arguments may have.
    fn folders(&self, shell: &Shell<'_>, args: &[Argument]) -> Option<Vec<(String, bool)>> {
        let mut found = Vec::new();
        for choice in 0..choices(args) {
            let texts: Vec<&str> = args.iter().map(|arg| arg.text(choice)).collect();
            if choice > 0 {
                let longest = texts.iter().map(|text| text.len()).max().unwrap_or(0);
                shell.spend(longest.max(texts.len()))?;
            }
            found.extend(self.folders_of(args, texts));
        }
        Some(found)
    }

    /// The folders removed when the texts of `args` are `texts`.
    fn folders_of(&self, args: &[Argument], mut texts: Vec<&str>) -> Vec<(String, bool)> {
        let option_in_doubt = args
            .iter()
            .zip(&texts)
            .any(|(arg, text)| !arg.certain && text.starts_with('-'))
            || args
                .iter()
                .skip(1)
                .zip(&texts)
                .any(|(value, option)| matches!(*option, "-name" | "-iname") && !value.certain);
        let operands = match self {
            Delete::Command(head) => super::operands_of(head, &texts),
            Delete::FedByFind => {
                texts.push("-delete");
                super::operands_of("find", &texts)
            }
            Delete::Fed => super::operands_of("rm", &texts),
        };
        let may_be_destination = match self {
            Delete::Command(head) if head == "mv" => {
                last_operand_if_rest_vanish(args, &texts, &operands)
            }
            _ => None,
        };
        operands
            .into_iter()
            .filter(|(path, at)| {
                // INVARIANT: The output of a command names no folder here.
                let is_read = !super::words::holds_output(path) || may_be_any_path(path);
                is_read && at.is_none_or(|at| !texts[at].is_empty())
            })
            .map(|(path, at)| {
                let read = match at {
                    Some(at) => args[at].certain,
                    None => args.iter().all(|arg| arg.certain),
                };
                let certain =
                    read && !option_in_doubt && (at.is_none() || at != may_be_destination);
                (path, certain)
            })
            .collect()
    }
}

/// The operand of a `mv` that is its destination when each argument after it
/// passes nothing. The first operand is a source in any case.
fn last_operand_if_rest_vanish(
    args: &[Argument],
    texts: &[&str],
    sources: &[(String, Option<usize>)],
) -> Option<usize> {
    let last = texts.iter().rposition(|text| !text.starts_with('-'))?;
    let names_its_destination = sources.iter().any(|(_, at)| *at == Some(last));
    if names_its_destination {
        return None;
    }
    let first = sources.first()?.1?;
    let at = args[..last].iter().rposition(|arg| arg.present)?;
    let rest_may_vanish = args[at + 1..].iter().all(|arg| !arg.present);
    (rest_may_vanish && at != first).then_some(at)
}

/// One argument the command gets.
struct Argument {
    /// Its text, or each text it may have when the guard cannot tell which.
    /// Never empty.
    texts: Vec<String>,
    /// True when its text was read in full and the shell surely passes it.
    certain: bool,
    /// False when it may pass nothing: it holds only unquoted unread text.
    present: bool,
    /// True when it may pass several arguments.
    many: bool,
}

impl Argument {
    fn new(text: &str, certain: bool, present: bool) -> Self {
        Argument {
            texts: vec![text.to_string()],
            certain,
            present,
            many: false,
        }
    }

    /// The text of this `choice`, or its last text when it has fewer.
    fn text(&self, choice: usize) -> &str {
        &self.texts[choice.min(self.texts.len() - 1)]
    }

    /// The pieces this argument splits into at each space, tab and line end.
    /// An argument with several texts stays one, which may be any piece.
    fn split(self) -> Vec<Argument> {
        let pieces = self.texts.iter().flat_map(|text| text.split(BREAKS));
        let mut pieces = pieces.filter(|piece| !piece.is_empty());
        if self.texts.len() == 1 {
            return pieces
                .map(|piece| Argument {
                    many: self.many,
                    ..Argument::new(piece, self.certain, self.present)
                })
                .collect();
        }
        let first = pieces.next().map(String::from);
        first
            .map(|first| Argument {
                texts: std::iter::once(first)
                    .chain(pieces.map(String::from))
                    .collect(),
                ..self
            })
            .into_iter()
            .collect()
    }
}

/// Where the shell splits an unquoted value.
const BREAKS: [char; 3] = [' ', '\t', '\n'];

/// The arguments one word turns into. The last one stays open for more text.
#[derive(Default)]
struct Arguments {
    ended: Vec<Argument>,
    open: Option<Argument>,
    /// True when the open argument may hold a value that adds no text to it.
    in_doubt: bool,
    /// True when the word names a whole list, which may pass nothing.
    names_list: bool,
}

impl Arguments {
    fn end(&mut self) {
        let in_doubt = std::mem::take(&mut self.in_doubt);
        self.ended.extend(self.open.take().map(|open| Argument {
            certain: open.certain && !in_doubt,
            ..open
        }));
    }

    fn starts_here(&self) -> bool {
        let open = self.open.as_ref();
        open.is_none_or(|open| open.texts.iter().all(String::is_empty))
    }
}

/// Which references in a text the shell splits.
#[derive(Clone, Copy)]
enum Quoting {
    /// Each reference carries its own split mark.
    Marked,
    /// The text is a stored value, split as a whole or not at all.
    Stored { splits: bool },
}

/// How one shell turns words into arguments.
struct Shell<'a> {
    variables: &'a Variables,
    /// Whether each `+=` ran.
    with_added: bool,
    /// Whether an unquoted variable is split into words.
    splits: bool,
    /// Whether a reference that passes a part of a value stays as typed.
    keeps_unsure: bool,
    reread: Reread,
    /// The bytes the values may still take.
    room: &'a Cell<usize>,
}

impl Shell<'_> {
    /// The arguments `words` pass. `certain` tells whether the shell surely
    /// passes these words.
    fn arguments(
        &self,
        words: &[guard::ShellWord],
        certain: bool,
        depth: usize,
    ) -> Option<Vec<Argument>> {
        let mut passed = Vec::new();
        for word in words {
            if depth > 0 {
                self.spend(1)?;
            }
            let mut arguments = Arguments::default();
            self.read(&word.text, Quoting::Marked, certain, depth, &mut arguments)?;
            let is_empty = arguments.ended.is_empty() && arguments.open.is_none();
            if word.quoted && is_empty && !arguments.names_list {
                arguments.open = Some(Argument::new("", certain, true));
            }
            arguments.end();
            passed.append(&mut arguments.ended);
        }
        Some(passed)
    }

    fn spend(&self, bytes: usize) -> Option<()> {
        let left = self.room.get().checked_sub(bytes);
        self.room.set(left.unwrap_or(0));
        left.map(|_| ())
    }

    /// Joins `next` to the open argument. Two that may each have several texts
    /// are paired in order.
    fn join(&self, out: &mut Arguments, next: Argument) -> Option<()> {
        let Some(open) = &mut out.open else {
            out.open = Some(next);
            return Some(());
        };
        if open.texts.len() == 1 && next.texts.len() == 1 {
            open.texts[0].push_str(&next.texts[0]);
        } else {
            let choices = open.texts.len().max(next.texts.len());
            let mut texts = Vec::new();
            for choice in 0..choices {
                let (start, end) = (open.text(choice), next.text(choice));
                self.spend(1 + start.len() + end.len())?;
                texts.push(format!("{start}{end}"));
            }
            open.texts = texts;
        }
        open.certain &= next.certain;
        open.present |= next.present;
        open.many |= next.many;
        Some(())
    }

    fn append(&self, out: &mut Arguments, text: &str, certain: bool, present: bool) -> Option<()> {
        self.join(out, Argument::new(text, certain, present))
    }

    /// Appends `text` as the shell splits it at each space, tab and line end.
    fn append_split(&self, out: &mut Arguments, text: &str, certain: bool) -> Option<()> {
        for (index, piece) in text.split(BREAKS).enumerate() {
            if index > 0 {
                out.end();
            }
            if !piece.is_empty() {
                self.append(out, piece, certain, true)?;
            }
        }
        Some(())
    }

    /// Appends `text` with each reference in it filled. `None` when the values
    /// pass the room left or nest too deep.
    fn read(
        &self,
        text: &str,
        quoting: Quoting,
        certain: bool,
        depth: usize,
        out: &mut Arguments,
    ) -> Option<()> {
        const SPECIAL: [char; 5] = ['$', OUTPUT, SPLIT_REFERENCE, FIELD_BREAK, LITERAL_DOLLAR];
        let mut at = 0;
        while let Some(c) = text[at..].chars().next() {
            match c {
                FIELD_BREAK if self.splits => out.end(),
                FIELD_BREAK => self.append(out, " ", certain, true)?,
                LITERAL_DOLLAR if self.keeps_unsure => {
                    self.append(out, &LITERAL_DOLLAR.to_string(), certain, true)?
                }
                LITERAL_DOLLAR => self.append(out, "$", certain, true)?,
                '$' | OUTPUT | SPLIT_REFERENCE => {
                    let is_marked = c == SPLIT_REFERENCE;
                    let start = if is_marked { at + c.len_utf8() } else { at };
                    let mut found = Reference::at(text, start, !self.splits);
                    let unquoted = match quoting {
                        Quoting::Marked => is_marked || found.splits,
                        Quoting::Stored { splits } => splits,
                    };
                    // A text value holds the words of a list as one text.
                    if matches!(quoting, Quoting::Stored { splits: false })
                        && found.subscript == Subscript::Every
                    {
                        found.subscript = Subscript::Joined;
                    }
                    at = found.end;
                    self.fill(&found, unquoted, certain, depth, out)?;
                    continue;
                }
                _ => {
                    let end = text[at..].find(SPECIAL).map_or(text.len(), |n| at + n);
                    let plain = &text[at..end];
                    if depth > 0 {
                        self.spend(plain.len())?;
                    }
                    match quoting {
                        Quoting::Stored { splits: true } => {
                            self.append_split(out, plain, certain)?
                        }
                        _ => self.append(out, plain, certain, true)?,
                    }
                    at = end;
                    continue;
                }
            }
            at += c.len_utf8();
        }
        Some(())
    }

    /// Appends the value `reference` stands for, or its own text when that
    /// value is unknown.
    fn fill(
        &self,
        reference: &Reference<'_>,
        unquoted: bool,
        certain: bool,
        depth: usize,
        out: &mut Arguments,
    ) -> Option<()> {
        self.spend(1)?;
        let is_reread = self.reread == Reread::Yes;
        if is_reread && depth > 0 && reference.text.starts_with('$') {
            let certain = certain && !reference.text.contains('µ');
            return self.append(out, reference.text, certain, true);
        }
        let unread = |out: &mut Arguments| {
            out.names_list |= reference.subscript == Subscript::Every;
            let present = !unquoted && reference.subscript != Subscript::Every;
            let marked;
            let text = if self.keeps_unsure && unquoted && reference.text.starts_with('$') {
                marked = format!("{SPLIT_REFERENCE}{}", reference.text);
                marked.as_str()
            } else {
                reference.text
            };
            let argument = Argument {
                // A run with no text of its own stands for a brace list.
                many: !present || matches!(text, ANY_NAME | ANY_PATH),
                ..Argument::new(text, false, present)
            };
            self.join(out, argument)
        };
        let Some(name) = reference.name else {
            return unread(out);
        };
        let is_part = reference.changed || reference.subscript == Subscript::One;
        if self.keeps_unsure && is_part {
            return unread(out);
        }
        let is_sure = certain && !(self.with_added && self.variables.is_added_to(name));
        let known = is_sure && !reference.changed;
        let value = self.variables.get(name, self.with_added);
        if value.is_some() && depth >= MAX_LIST_DEPTH {
            return None;
        }
        out.in_doubt |= value.is_some() && !is_sure;
        let splits = unquoted && self.splits;
        match value {
            Some(Value::List(words)) => {
                let mut passed = self.arguments(words, known, depth + 1)?;
                // `$NAME` passes the first word in bash, and each word in zsh.
                if reference.subscript == Subscript::None && (self.splits || !unquoted) {
                    passed.truncate(1);
                }
                if splits {
                    passed = passed.into_iter().flat_map(Argument::split).collect();
                }
                let every = match reference.subscript {
                    Subscript::Every | Subscript::None => true,
                    Subscript::Joined => unquoted || passed.len() < 2,
                    Subscript::One => false,
                };
                if every {
                    self.append_every(out, passed)
                } else if self.keeps_unsure {
                    unread(out)
                } else if is_reread && reference.subscript == Subscript::Joined {
                    self.append_joined(out, passed)
                } else {
                    self.append_one_of(out, passed)
                }
            }
            // A plain name left in a stored value had no value there.
            Some(Value::Text(value))
                if depth == 0 || reference.changed || reference.subscript != Subscript::None =>
            {
                let known = known && reference.subscript != Subscript::One;
                if value.is_empty() && !unquoted {
                    self.append(out, "", known, true)?;
                }
                self.read(value, Quoting::Stored { splits }, known, depth + 1, out)
            }
            None if is_reread && reference.text == "$HOME" => {
                self.append(out, "$HOME", certain, true)
            }
            None if matches!(name, "HOME" | UNSET_HOME) && out.starts_here() => {
                let known = known && reference.subscript != Subscript::One;
                self.append(out, "$HOME", known, true)
            }
            _ => unread(out),
        }
    }

    /// Appends the words of a list. The first joins the open argument, and the
    /// last stays open.
    fn append_every(&self, out: &mut Arguments, passed: Vec<Argument>) -> Option<()> {
        out.names_list = true;
        for (index, argument) in passed.into_iter().enumerate() {
            if index > 0 {
                out.end();
            }
            self.join(out, argument)?;
        }
        Some(())
    }

    /// Appends the words of a list as one text, with a space between them.
    fn append_joined(&self, out: &mut Arguments, passed: Vec<Argument>) -> Option<()> {
        for (index, argument) in passed.into_iter().enumerate() {
            if index > 0 {
                self.append(out, " ", true, true)?;
            }
            self.join(out, argument)?;
        }
        Some(())
    }

    /// Appends one word of a list, when the guard cannot tell which.
    fn append_one_of(&self, out: &mut Arguments, passed: Vec<Argument>) -> Option<()> {
        let texts: Vec<String> = passed.into_iter().flat_map(|arg| arg.texts).collect();
        if texts.is_empty() {
            return Some(());
        }
        let one = Argument {
            texts,
            certain: false,
            present: true,
            many: false,
        };
        self.join(out, one)
    }
}

/// Which words of a list a reference names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Subscript {
    None,
    /// `[@]`
    Every,
    /// `[*]`, which quotes join into one word.
    Joined,
    /// Any other subscript.
    One,
}

/// A `$NAME`, a `${...}` or a command output in a text.
struct Reference<'t> {
    text: &'t str,
    end: usize,
    /// The variable whose value it passes, or `None` when no value is known.
    name: Option<&'t str>,
    subscript: Subscript,
    /// True when it may pass only a part of that value, or other text.
    changed: bool,
    /// True when it is an unread run outside quotes.
    splits: bool,
}

impl<'t> Reference<'t> {
    /// The reference that starts at byte `start` of `text`. A subscript after
    /// a name without braces counts only `in_zsh`.
    fn at(text: &'t str, start: usize, in_zsh: bool) -> Self {
        let rest = &text[start..];
        let mut splits = false;
        let (length, named) = if let Some(run) = rest.strip_prefix(OUTPUT) {
            let body = &run[..run.find(OUTPUT).unwrap_or(run.len())];
            let length = (2 * OUTPUT.len_utf8() + body.len()).min(rest.len());
            splits = body.starts_with(SPLITS);
            // A bare word in a run is a command, since `${NAME}` is never held.
            let named = Named::in_body(body.trim_start_matches(SPLITS))
                .filter(|named| named.changed || named.subscript != Subscript::None);
            splits &= !named.as_ref().is_some_and(|named| named.quoted);
            (length, named)
        } else if let Some(body) = rest
            .strip_prefix("${")
            .and_then(|body| Some(&body[..body.find('}')?]))
        {
            ("${}".len() + body.len(), Named::in_body(body))
        } else if let Some(after) = rest.strip_prefix('$') {
            let mut length = name_length(after);
            if in_zsh && length > 0 && after[length..].starts_with('[') {
                length += after[length..].find(']').map_or(0, |at| at + 1);
            }
            if length == 0 {
                length = after.chars().next().map_or(0, char::len_utf8);
            }
            ('$'.len_utf8() + length, Named::in_body(&after[..length]))
        } else {
            // The command itself holds the mark character, with no `$` after it.
            (0, None)
        };
        let passes_any_words = matches!(&rest[..length], "$@" | "$*");
        Reference {
            text: &rest[..length],
            end: start + length,
            name: named.as_ref().map(|named| named.name),
            subscript: match &named {
                Some(named) => named.subscript,
                None if passes_any_words => Subscript::Every,
                None => Subscript::None,
            },
            changed: named.is_some_and(|named| named.changed),
            splits,
        }
    }
}

/// The bytes of the variable name that starts `text`.
fn name_length(text: &str) -> usize {
    if text.starts_with(|c: char| c.is_ascii_digit()) {
        return 0;
    }
    text.find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(text.len())
}

/// The variable a `${...}` passes.
struct Named<'t> {
    name: &'t str,
    subscript: Subscript,
    /// True when it may pass only a part of the value, or other text.
    changed: bool,
    /// True when quotes inside the braces keep each word whole.
    quoted: bool,
}

impl<'t> Named<'t> {
    /// Reads the text between the braces. `None` for a count, and for
    /// `${NAME:+word}`, which passes `word`. That word may be the list itself,
    /// as in `${NAME[@]+"${NAME[@]}"}`.
    fn in_body(body: &'t str) -> Option<Self> {
        const CHANGES: [char; 11] = [':', '-', '=', '?', '%', '#', '/', '^', ',', '@', '~'];
        let (name, mut tail) = body.split_at(name_length(body));
        let mut subscript = Subscript::None;
        if let Some(end) = tail.find(']').filter(|_| tail.starts_with('[')) {
            subscript = match &tail[1..end] {
                "@" => Subscript::Every,
                "*" => Subscript::Joined,
                _ => Subscript::One,
            };
            tail = &tail[end + 1..];
        }
        let word = tail.strip_prefix(":+").or_else(|| tail.strip_prefix('+'));
        let quoted =
            word.is_some_and(|word| word.ends_with(&[OUTPUT_BREAK; 2].iter().collect::<String>()));
        if let Some(word) = word {
            let list = word.trim_matches(OUTPUT_BREAK).strip_prefix(name)?;
            if subscript == Subscript::None || list != "[@]" {
                return None;
            }
            subscript = Subscript::Every;
        }
        let changed = word.is_none() && tail.starts_with(CHANGES);
        let is_read = tail.is_empty() || changed || word.is_some();
        (!name.is_empty() && is_read).then_some(Named {
            name,
            subscript,
            changed,
            quoted,
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_spent_budget_stays_spent() {
        let list = "A=(x); ".to_string() + &"A=(\"${A[@]}\" \"${A[@]}\"); ".repeat(40);
        let command = format!("{list}{}", "rm -rf \"${A[@]}\"; ".repeat(300));
        let temp = tempfile::tempdir().unwrap();
        let scan = super::super::TargetScan::read(Some(temp.path()), None, |scan, scope| {
            scan.shell(&command, scope, true, 0)
        });
        assert!(scan.limit_reached);
        assert_eq!(scan.passed_room, 0);
    }
}

//! The older values a variable may still hold, each with the worlds it holds in.

use super::super::later;
use super::super::worlds::{Outcomes, Worlds};
use super::super::{words, MAX_FILL_BYTES};
use super::{only_assigns, Holds, OpenList, Renamed, Value, Variable, Variables};
use crate::engine::command_guard::ShellWord;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The most values one variable keeps. Past it, a delete that uses it asks.
const MAX_ALTERNATIVES: usize = 32;
/// The most ways one command is read. INVARIANT: Past it, each variable in doubt
/// may be any path, so a delete that uses it asks.
const MAX_CHOICES: usize = 32;
/// The name of a list whose `)` has not come yet. No shell name holds a `(`.
const OPEN_LIST: &str = "(";
/// The names a shell makes readonly, or refuses some values for.
const SHELL_READONLY: [&str; 14] = [
    "BASHOPTS",
    "BASH_VERSINFO",
    "EGID",
    "EUID",
    "GID",
    "PPID",
    "SHELLOPTS",
    "TTY",
    "TTYIDLE",
    "UID",
    "USERNAME",
    "ZSH_EVAL_CONTEXT",
    "ZSH_SUBSHELL",
    "status",
];

/// One value a variable may hold. It holds none when `variable` is unset.
#[derive(Clone)]
struct Alternative {
    variable: Variable,
    is_empty_argument: bool,
    worlds: Worlds,
    /// Where the tests of its own text come out as they do with this value.
    /// INVARIANT: This rules out the value alone, and never narrows where a
    /// command runs. A command the guard cannot read may have set the variable
    /// since, so such a test proves nothing about another one.
    tied: Worlds,
}

impl Alternative {
    fn within(&self, worlds: &Worlds) -> Option<Self> {
        let worlds = self.worlds.and(worlds);
        (!worlds.and(&self.tied).is_never()).then(|| Self {
            worlds,
            ..self.clone()
        })
    }
}

/// What the choices of one command did to a variable.
#[derive(Clone)]
struct Assigned {
    before: Vec<Alternative>,
    new: Vec<Alternative>,
    /// The choices that set it, by their number.
    by: BTreeSet<usize>,
    /// Where the command ran and the older value may still be there.
    failed: Worlds,
}

/// What the reading of one command knows of the variables it sets.
#[derive(Clone, Default)]
struct Command {
    /// What each variable the current choice has set held before.
    journal: HashMap<String, Vec<Alternative>>,
    /// The lists of the variables the command reads.
    set_aside: HashMap<String, Vec<Alternative>>,
    assigned: BTreeMap<String, Assigned>,
    /// The values that the text of an `eval` left in the current choice.
    brought: HashMap<String, Vec<Alternative>>,
}

/// The command around the text of an `eval` that is being read.
#[derive(Clone)]
struct Outside {
    command: Command,
    open: Option<OpenList>,
    /// Each variable that the text has set.
    changed: BTreeSet<String>,
}

/// INVARIANT: The primary value of a variable, the one [`Variables::get`] reads,
/// is always the newest in its list.
#[derive(Clone, Default)]
pub(in super::super) struct Older {
    /// Each variable that may hold more than one value.
    alternatives: HashMap<String, Vec<Alternative>>,
    command: Command,
    outside: Vec<Outside>,
    readonly: BTreeSet<String>,
}

impl Older {
    /// Points each reference to `from` at `to`. True when one changed.
    pub(super) fn rename(&mut self, from: &str, to: &str, which: Renamed) -> bool {
        let outside = self.outside.iter_mut().map(|outside| &mut outside.command);
        let mut renamed = false;
        let mut rename = |list: &mut Vec<Alternative>| {
            for alternative in list {
                renamed |= alternative.variable.rename(from, to, which);
            }
        };
        self.alternatives.values_mut().for_each(&mut rename);
        for command in outside.chain([&mut self.command]) {
            command.journal.values_mut().for_each(&mut rename);
            command.set_aside.values_mut().for_each(&mut rename);
            command.brought.values_mut().for_each(&mut rename);
            for assigned in command.assigned.values_mut() {
                rename(&mut assigned.before);
                rename(&mut assigned.new);
            }
        }
        renamed
    }

    /// Gives the frozen name `to` the values that `from` may hold.
    pub(super) fn copy(&mut self, from: &str, to: &str) {
        if let Some(list) = self.alternatives.get(from).cloned() {
            self.alternatives.insert(to.to_string(), list);
        }
    }

    /// Notes for the command around this text that `name`, which held `before`,
    /// changes.
    fn tell_outside(&mut self, name: &str, before: &[Alternative]) {
        let before = self.command.set_aside.get(name).map_or(before, |list| list);
        let Some(outside) = self.outside.last_mut() else {
            return;
        };
        if outside.changed.insert(name.to_string()) {
            let journal = outside.command.journal.entry(name.to_string());
            journal.or_insert_with(|| before.to_vec());
        }
    }
}

/// One way to read a command: a value for each variable in doubt, and the
/// worlds where they meet.
pub(in super::super) struct Choice {
    picks: Vec<(String, Alternative)>,
    pub(in super::super) world: Worlds,
}

impl Choice {
    pub(in super::super) fn only(world: Worlds) -> Self {
        Self {
            picks: Vec::new(),
            world,
        }
    }

    /// The value it picked for `name`, when that was in doubt.
    pub(in super::super) fn picked(&self, name: &str) -> Option<&Value> {
        let mut picks = self.picks.iter();
        let (_, alternative) = picks.find(|(picked, _)| picked == name)?;
        alternative.variable.set.as_ref()
    }
}

/// A choice whose variables are not all picked yet.
#[derive(Clone)]
struct Partial {
    /// Each name, with the number of its value.
    picks: Vec<(String, usize)>,
    world: Worlds,
    unread: Vec<String>,
    seen: BTreeSet<String>,
}

impl Variables {
    pub(in super::super) fn follows_older(&self) -> bool {
        self.older.is_some()
    }

    pub(in super::super) fn with_older(self) -> Self {
        Self {
            older: Some(Older::default()),
            ..self
        }
    }

    /// Notes what `name` holds before the current choice sets it.
    pub(super) fn note(&mut self, name: &str) {
        let Some(older) = &self.older else {
            return;
        };
        if older.command.journal.contains_key(name) {
            return;
        }
        let before = older.alternatives.get(name).cloned();
        let before = before.unwrap_or_else(|| vec![self.current(name, Worlds::always())]);
        if let Some(older) = &mut self.older {
            older.tell_outside(name, &before);
            older.alternatives.remove(name);
            older.command.journal.insert(name.to_string(), before);
        }
    }

    fn current(&self, name: &str, worlds: Worlds) -> Alternative {
        Alternative {
            variable: self.by_name.get(name).cloned().unwrap_or_default(),
            is_empty_argument: self.empty_arguments.contains(name),
            worlds,
            tied: Worlds::always(),
        }
    }

    /// Makes `alternative` what `name` holds, without a note of it.
    fn set(&mut self, name: &str, alternative: &Alternative) {
        let variable = alternative.variable.clone();
        self.bytes += variable.bytes();
        let old = self.by_name.insert(name.to_string(), variable);
        self.bytes -= old.map_or(0, |old| old.bytes());
        if alternative.is_empty_argument {
            self.empty_arguments.insert(name.to_string());
        } else {
            self.empty_arguments.remove(name);
        }
    }

    /// Gives each reference to `name` in another value a name of its own, so the
    /// choices may set `name` apart.
    pub(super) fn detach(&mut self, name: &str) {
        self.freeze(
            name,
            &mut Value::Text(String::new()),
            &mut None,
            MAX_FILL_BYTES,
        );
    }

    /// Each way to read `command` where it `runs`, by the values its variables
    /// may hold there. INVARIANT: [`Variables::join`] must follow.
    pub(in super::super) fn split(&mut self, command: &str, runs: &Worlds) -> Vec<Choice> {
        let Some(older) = &mut self.older else {
            return vec![Choice::only(runs.clone())];
        };
        older.command = Command::default();
        if older.alternatives.is_empty() {
            return vec![Choice::only(runs.clone())];
        }
        let mut names = names_in(command);
        names.push(OPEN_LIST.to_string());
        let is_set = |after: &str| after.starts_with(['=', '[']) || after.starts_with(":=");
        let set = names_with(command, |_, after| is_set(after) || after.starts_with("+="));
        for name in names.iter().filter(|name| set.contains(*name)) {
            if self.alternatives_of(name).is_some() {
                self.detach(name);
            }
        }
        let choices = self.choices(names, runs);
        let Some(older) = &mut self.older else {
            return choices;
        };
        for (name, _) in choices.iter().flat_map(|choice| &choice.picks) {
            if let Some(list) = older.alternatives.remove(name) {
                older.command.set_aside.insert(name.clone(), list);
            }
        }
        choices
    }

    fn choices(&self, names: Vec<String>, runs: &Worlds) -> Vec<Choice> {
        let mut unfinished = vec![Partial {
            picks: Vec::new(),
            world: runs.clone(),
            unread: names.clone(),
            seen: BTreeSet::new(),
        }];
        let mut finished: Vec<Partial> = Vec::new();
        while let Some(mut partial) = unfinished.pop() {
            let Some(name) = partial.unread.pop() else {
                finished.push(partial);
                continue;
            };
            if !partial.seen.insert(name.clone()) {
                unfinished.push(partial);
                continue;
            }
            let Some(list) = self.alternatives_of(&name) else {
                let variable = self.variable(&name);
                partial
                    .unread
                    .extend(variable.into_iter().flat_map(names_held));
                unfinished.push(partial);
                continue;
            };
            let within = |one: &Alternative| Some(one.within(&partial.world)?.worlds);
            let all = list.iter().enumerate();
            let mut fits: Vec<_> = all
                .filter_map(|(at, one)| Some((at, within(one)?)))
                .collect();
            if fits.is_empty() {
                fits = vec![(list.len() - 1, partial.world.clone())];
            }
            let last = fits.pop();
            let pick = |mut next: Partial, (at, world): (usize, Worlds)| {
                next.picks.push((name.clone(), at));
                next.world = world;
                next.unread.extend(names_held(&list[at].variable));
                next
            };
            // A long command names many variables, so only a real choice copies.
            for fit in fits {
                unfinished.push(pick(partial.clone(), fit));
            }
            unfinished.extend(last.map(|fit| pick(partial, fit)));
            if unfinished.len() + finished.len() > MAX_CHOICES {
                return vec![self.any_path_choice(names, runs)];
            }
        }
        let pick = |(name, at): (String, usize)| {
            let alternative = self.alternatives_of(&name)?[at].clone();
            Some((name, alternative))
        };
        let choice = |partial: Partial| Choice {
            picks: partial.picks.into_iter().filter_map(pick).collect(),
            world: partial.world,
        };
        finished.into_iter().map(choice).collect()
    }

    /// A choice where each variable in doubt that `names` lead to may be any
    /// path.
    fn any_path_choice(&self, names: Vec<String>, runs: &Worlds) -> Choice {
        let mut picks = Vec::new();
        let mut unread = names;
        let mut seen = BTreeSet::new();
        while let Some(name) = unread.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            match self.alternatives_of(&name) {
                None => unread.extend(self.variable(&name).into_iter().flat_map(names_held)),
                Some(list) => {
                    unread.extend(list.iter().flat_map(|one| names_held(&one.variable)));
                    picks.push((name, any_path(runs.clone())));
                }
            }
        }
        Choice {
            picks,
            world: runs.clone(),
        }
    }

    fn alternatives_of(&self, name: &str) -> Option<&Vec<Alternative>> {
        self.older.as_ref()?.alternatives.get(name)
    }

    /// Gives each variable in doubt the value `choice` picked for it.
    pub(in super::super) fn choose(&mut self, choice: &Choice) {
        for (name, alternative) in &choice.picks {
            self.set(name, alternative);
        }
        self.open = self
            .by_name
            .get_mut(OPEN_LIST)
            .and_then(|list| list.open.take())
            .map(|list| *list);
    }

    /// True when one of the variables the current choice set may refuse it.
    pub(in super::super) fn set_readonly(&self) -> bool {
        self.older.as_ref().is_some_and(|older| {
            let mut names = older.command.journal.keys();
            names.any(|name| older.may_refuse(name))
        })
    }

    /// Ends choice number `at`, which ran in `world`. The older values stay
    /// where it `failed`. Then the variables hold again what they held before.
    pub(in super::super) fn collect(&mut self, at: usize, world: &Worlds, failed: &Worlds) {
        if let Some(list) = self.open.take() {
            self.note(OPEN_LIST);
            let open = Some(Box::new(list));
            let variable = Variable {
                open,
                ..Variable::default()
            };
            self.by_name.insert(OPEN_LIST.to_string(), variable);
        } else if self.by_name.contains_key(OPEN_LIST) {
            self.note(OPEN_LIST);
            self.by_name.remove(OPEN_LIST);
        }
        let names: Vec<String> = match &self.older {
            Some(older) => older.command.journal.keys().cloned().collect(),
            None => return,
        };
        if names.len() > 1 {
            names.iter().for_each(|name| self.detach(name));
        }
        for name in names {
            let current = self.current(&name, world.clone());
            let Some(Older { command, .. }) = &mut self.older else {
                return;
            };
            let new = command.brought.remove(&name);
            let Some(before) = command.journal.remove(&name) else {
                continue;
            };
            let last = before.last().cloned();
            let assigned = command.assigned.entry(name.clone());
            let assigned = assigned.or_insert_with(|| Assigned {
                before,
                new: Vec::new(),
                by: BTreeSet::new(),
                failed: Worlds::never(),
            });
            assigned.new.extend(new.unwrap_or_else(|| vec![current]));
            assigned.by.insert(at);
            assigned.failed.extend(failed);
            if let Some(last) = last {
                self.set(&name, &last);
            }
        }
    }

    /// Ends the command that ran as `choices`. Each variable it set keeps the
    /// older values where the script may `skip` the command.
    pub(in super::super) fn join(&mut self, choices: &[Choice], skip: &Worlds) {
        let Some(older) = &mut self.older else {
            return;
        };
        let mut set_aside = std::mem::take(&mut older.command.set_aside);
        let assigned = std::mem::take(&mut older.command.assigned);
        for (name, assigned) in assigned {
            let mut stays = skip.clone().or(&assigned.failed);
            for (at, choice) in choices.iter().enumerate() {
                if !assigned.by.contains(&at) {
                    stays.extend(&choice.world);
                }
            }
            let before = set_aside.remove(&name).unwrap_or(assigned.before);
            let old = before.iter().filter_map(|one| one.within(&stays));
            self.hold(&name, old.chain(assigned.new).collect());
        }
        for (name, list) in set_aside {
            self.hold(&name, list);
        }
    }

    /// Starts the text that an `eval` runs in this shell. INVARIANT:
    /// [`Variables::leave_eval`] must follow.
    pub(in super::super) fn enter_eval(&mut self) {
        let open = self.open.take();
        if let Some(older) = &mut self.older {
            older.outside.push(Outside {
                command: std::mem::take(&mut older.command),
                open,
                changed: BTreeSet::new(),
            });
        }
    }

    /// Ends that text, which the shell ran in `world`. It is reading number `nth`
    /// of the command. The current choice then gives each variable the text set
    /// every value it left. Until then they hold what they held before. Returns
    /// their names.
    pub(in super::super) fn leave_eval(&mut self, nth: usize, world: &Worlds) -> BTreeSet<String> {
        let outside = self.older.as_mut().and_then(|older| older.outside.pop());
        let (Some(outside), Some(older)) = (outside, &mut self.older) else {
            return BTreeSet::new();
        };
        older.command = outside.command;
        self.open = outside.open;
        let mut names = outside.changed;
        names.iter().for_each(|name| self.detach(name));
        for name in &names {
            let current = self.current(name, Worlds::always());
            let Some(older) = &mut self.older else {
                break;
            };
            let left = older.alternatives.remove(name);
            let left = left.unwrap_or_else(|| vec![current]);
            let before = older.command.journal.get(name).cloned().unwrap_or_default();
            older.tell_outside(name, &before);
            if is_of_the_shell(name) {
                let brought = older.command.brought.entry(name.clone());
                let first = || if nth == 0 { Vec::new() } else { before.clone() };
                let left = left.iter().filter_map(|one| one.within(world));
                brought.or_insert_with(first).extend(left);
            } else {
                older.command.journal.remove(name);
            }
            self.hold(name, before);
        }
        names.retain(|name| is_of_the_shell(name));
        if let Some(older) = &mut self.older {
            let Command {
                journal,
                set_aside,
                brought,
                ..
            } = &mut older.command;
            // Another reading of the text set these, and this one left them.
            for (name, list) in brought
                .iter_mut()
                .filter(|(name, _)| !names.contains(*name))
            {
                list.extend(journal.get(name).into_iter().flatten().cloned());
            }
            // A test in the text may have tied a value this choice picked.
            older
                .alternatives
                .retain(|name, _| !set_aside.contains_key(name));
        }
        names
    }

    /// True when the text of an `eval` set a variable in the current choice.
    pub(in super::super) fn has_brought(&self) -> bool {
        let older = self.older.as_ref();
        older.is_some_and(|older| !older.command.brought.is_empty())
    }

    /// Makes `folders` all that `name` may hold, each in its worlds, the newest
    /// last. Only the reading of older values keeps more than one.
    pub(in super::super) fn hold_folders(&mut self, name: &str, folders: Vec<(String, Worlds)>) {
        let folder = |(text, worlds): (String, Worlds)| Alternative {
            variable: Variable {
                holds: Holds::TEXT,
                set: Some(Value::Text(text)),
                ..Variable::default()
            },
            is_empty_argument: false,
            worlds,
            tied: Worlds::always(),
        };
        self.hold(name, folders.into_iter().map(folder).collect());
    }

    /// Makes `value` all that the argument `name` holds, whatever choice or
    /// branch reads it. Unless `surely`, it counts as in
    /// [`Variables::bind_value`]. True when it did not fit.
    pub(in super::super) fn hold_argument(
        &mut self,
        name: &str,
        value: Value,
        surely: bool,
    ) -> bool {
        let holds = Holds::of(&value);
        let (set, added) = if surely {
            (Some(value), None)
        } else {
            (None, Some(value))
        };
        let variable = Variable {
            holds: if surely {
                holds
            } else {
                holds.or(Holds::UNSET)
            },
            set,
            added,
            ..Variable::default()
        };
        if variable.bytes() > self.room(name, MAX_FILL_BYTES) {
            return true;
        }
        let one = Alternative {
            variable,
            is_empty_argument: false,
            worlds: Worlds::always(),
            tied: Worlds::always(),
        };
        self.hold(name, vec![one]);
        false
    }

    /// Makes `list` all that `name` may hold, the newest last.
    fn hold(&mut self, name: &str, list: Vec<Alternative>) {
        let mut known: Vec<Alternative> = Vec::with_capacity(list.len());
        for one in list {
            let same = known.iter().position(|had| {
                had.variable == one.variable && had.is_empty_argument == one.is_empty_argument
            });
            let merged = match same.map(|at| known.remove(at)) {
                None => one,
                Some(had) => Alternative {
                    worlds: one.worlds.or(&had.worlds),
                    tied: one.tied.or(&had.tied),
                    ..one
                },
            };
            known.push(merged);
        }
        let bytes: usize = known.iter().map(|one| one.variable.bytes()).sum();
        if known.len() > MAX_ALTERNATIVES || known.len() > 1 && bytes > MAX_FILL_BYTES {
            known = vec![any_path(Worlds::always())];
        }
        let Some(last) = known.last().cloned() else {
            return;
        };
        self.set(name, &last);
        if let Some(older) = &mut self.older {
            if known.len() > 1 {
                older.alternatives.insert(name.to_string(), known);
            } else {
                older.alternatives.remove(name);
                if last.variable.is_unset() && last.variable.open.is_none() {
                    self.by_name.remove(name);
                }
            }
        }
    }

    /// Ties each value of `name` to how the test `decision` comes out with it.
    pub(in super::super) fn tie(
        &mut self,
        name: &str,
        decision: u32,
        mut passes: impl FnMut(&Self) -> Option<bool>,
    ) {
        let mut list = match self.alternatives_of(name) {
            Some(list) => list.clone(),
            None if self.older.is_some() && self.by_name.contains_key(name) => {
                vec![self.current(name, Worlds::always())]
            }
            None => return,
        };
        let last = list[list.len() - 1].clone();
        for alternative in &mut list {
            self.set(name, alternative);
            alternative.tied = match passes(self) {
                Some(true) => alternative.tied.with(Outcomes::passed(decision)),
                Some(false) => alternative.tied.with(Outcomes::failed(decision)),
                None => continue,
            };
        }
        self.set(name, &last);
        if let Some(older) = &mut self.older {
            older.alternatives.insert(name.to_string(), list);
        }
    }

    /// Notes each name that the command `words` makes readonly.
    pub(in super::super) fn note_readonly(&mut self, words: &[ShellWord]) {
        let Some(older) = self.older.as_mut().filter(|_| makes_readonly(words)) else {
            return;
        };
        let operands = words.iter().skip(1).filter(|w| !w.text.starts_with('-'));
        let names = operands.map(|word| word.text.split(['=', '+']).next().unwrap_or(""));
        older.readonly.extend(names.map(String::from));
    }
}

impl Older {
    fn may_refuse(&self, name: &str) -> bool {
        self.readonly.contains(name) || SHELL_READONLY.contains(&name)
    }
}

/// True when the shell may refuse an assignment in the command `words`,
/// whatever names it sets.
pub(in super::super) fn may_fail(words: &[ShellWord], in_function: bool) -> bool {
    let is_local = words.first().is_some_and(|word| word.text == "local");
    is_local && !in_function || redirect_may_fail(words)
}

/// True when one of `words` opens a file, so the shell may skip the command.
/// `/dev/null` always opens, and so do the three descriptors that a shell starts
/// with, as in `2>&1`. A copy of another one fails when it is closed.
pub(in super::super) fn redirect_may_fail(words: &[ShellWord]) -> bool {
    words.iter().enumerate().any(|(index, word)| {
        let Some(at) = word.redirect_at else {
            return false;
        };
        let target = word.text[at..].trim_start_matches(['<', '>', '&', '|']);
        let next = || words.get(index + 1).map_or("", |next| &next.text);
        let target = if target.is_empty() { next() } else { target };
        let is_copy = word.text[at..].contains('&') && matches!(target, "-" | "0" | "1" | "2");
        !is_copy && target != "/dev/null"
    })
}

/// True when the command `words` only sets variables, so it always passes. A
/// command output in it may fail.
pub(in super::super) fn surely_passes(words: &[ShellWord]) -> bool {
    let sets = |word: &ShellWord| word.text.contains('=') && !word.text.starts_with('=');
    words.iter().any(sets)
        && only_assigns(words)
        && !words.iter().any(|word| word.text.contains(words::OUTPUT))
}

/// True when the command `words` leaves what it sets to the shell itself.
pub(in super::super) fn sets_for_the_shell(words: &[ShellWord]) -> bool {
    let is_prefix = |word: &&ShellWord| ["eval", "builtin", "command"].contains(&&*word.text);
    only_assigns(&words[words.iter().take_while(is_prefix).count()..])
}

/// True when the command `words` is an `eval` with nothing set in front of it.
pub(in super::super) fn is_eval(words: &[ShellWord]) -> bool {
    let mut texts = words.iter().map(|word| word.text.as_str());
    texts.find(|text| !["builtin", "command"].contains(text)) == Some("eval")
}

/// True for a name that a script may set, and not one that the guard made.
pub(super) fn is_of_the_shell(name: &str) -> bool {
    name != OPEN_LIST && !name.contains('µ')
}

/// True when the shell may refuse a later assignment because of `words`.
pub(in super::super) fn makes_readonly(words: &[ShellWord]) -> bool {
    let mut texts = words.iter().map(|word| word.text.as_str());
    match texts.next() {
        Some("readonly") => true,
        Some("declare" | "typeset" | "local" | "export") => texts
            .take_while(|text| text.starts_with('-'))
            .any(|text| text.contains('r')),
        _ => false,
    }
}

fn any_path(worlds: Worlds) -> Alternative {
    Alternative {
        variable: Variable {
            set: Some(Value::Text(words::ANY_PATH.to_string())),
            ..Variable::default()
        },
        is_empty_argument: false,
        worlds,
        tied: Worlds::always(),
    }
}

/// The names that may be read in `command`. A name that `=` follows is only set
/// there.
fn names_in(command: &str) -> Vec<String> {
    let is_read =
        |before: &str, after: &str| !after.starts_with('=') || before.ends_with(['$', '{']);
    names_with(command, is_read).into_iter().collect()
}

/// The names in `command` where `counts` holds for the text before and after.
fn names_with(command: &str, counts: impl Fn(&str, &str) -> bool) -> BTreeSet<String> {
    let is_name = super::is_name_part;
    let mut names = BTreeSet::new();
    let mut at = 0;
    while let Some(start) = command[at..].find(is_name).map(|found| at + found) {
        let rest = &command[start..];
        let end = start + rest.find(|c| !is_name(c)).unwrap_or(rest.len());
        if counts(&command[..start], &command[end..]) {
            names.insert(command[start..end].to_string());
        }
        at = end;
    }
    names
}

/// The names that the values of `variable` still hold a reference to.
fn names_held(variable: &Variable) -> Vec<String> {
    let mut names = BTreeSet::new();
    let mut read = |text: &str| {
        if text.contains('$') {
            names.extend(later::variable_names(text).map(String::from));
        }
    };
    let open = variable.open.iter().flat_map(|list| {
        let words = list.list.words.iter().chain(&list.list.added_words);
        words.map(|word| word.text.as_str())
    });
    open.for_each(&mut read);
    for value in variable.values() {
        match value {
            Value::Text(text) => read(text),
            Value::List(words) => words.iter().for_each(|word| read(&word.text)),
        }
    }
    names.into_iter().collect()
}

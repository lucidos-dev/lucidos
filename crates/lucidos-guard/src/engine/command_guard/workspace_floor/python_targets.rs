//! Which folders the `rmtree` calls in Python code delete.

use super::operations;
use super::python_blocks::{Blocks, Body, Exclusive, Statement};
use crate::engine::command_guard as guard;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path};
use std::rc::Rc;
use std::sync::LazyLock;

const MAX_NESTING: usize = 16;
/// The longest path Linux takes. A longer one names no folder.
const MAX_PATH_LEN: usize = 4096;
/// Bounds the work on generated code. One unit is about one byte read.
const WORK_BUDGET: usize = 1 << 22;
const WORK_PER_READING: usize = 64;
/// The most values one name may have at one place. More of them asks.
const MAX_VALUES: usize = 16;
/// The most ways to read one expression whose names have several values.
const MAX_READINGS: usize = 64;
/// The most steps up that one `.parents[n]` is followed.
const MAX_CLIMB: usize = 64;
/// Stands for a name this reader cannot spell. No path holds it.
const UNSPELLED: char = '\0';

#[derive(Default)]
pub(super) struct CallTargets {
    pub(super) paths: Vec<CallTarget>,
    /// True when the budget ran out, so a target may be missing.
    pub(super) limit_reached: bool,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct CallTarget {
    pub(super) path: String,
    /// True when the call certainly deletes it.
    pub(super) certain: bool,
    pub(super) is_new_reading: bool,
}

impl CallTargets {
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.paths.is_empty() && !self.limit_reached
    }
}

pub(super) fn call_targets(code: &str) -> CallTargets {
    static CALL: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\brmtree\s*\(\s*(?:path\s*=\s*)?").unwrap());
    if !CALL.is_match(code) {
        return CallTargets::default();
    }
    let identifiers = operations::python_identifiers(code);
    let is_code = |at: usize| {
        identifiers
            .as_ref()
            .is_none_or(|words| words.binary_search_by_key(&at, |word| word.start).is_ok())
    };
    let placed = identifiers.is_some();
    let mut reader = Reader::new(code);
    reader.read_bindings(is_code);

    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |value: Value, certain: bool| {
        let target = CallTarget {
            certain: certain && value.certain && placed,
            path: value.path,
            is_new_reading: value.is_new_reading,
        };
        if seen.insert(target.clone()) {
            paths.push(target);
        }
    };
    let mut arguments = HashSet::new();
    let mut is_cut = false;
    for call in CALL.find_iter(code) {
        if !is_code(call.start()) {
            continue;
        }
        let at = call.end();
        let now = Moment {
            at,
            later: None,
            grouped: true,
        };
        reader.later_bindings.set(0);
        let read = reader.readings(|| reader.expression(at, now, 0).0);
        is_cut |= read.is_cut;
        for value in read.values.into_iter().flatten() {
            add(value, true);
        }
        // INVARIANT: A function can run after a binding that follows it in the
        // text. Each later binding may be the value the call sees.
        let later = reader.later_bindings.get();
        if later == 0 {
            continue;
        }
        let end = reader.skip_unread(at).unwrap_or(code.len());
        if !arguments.insert(&code[at..end]) {
            continue;
        }
        for index in 0..later {
            if !reader.spend(WORK_PER_READING) {
                break;
            }
            let now = Moment {
                later: Some(index),
                ..now
            };
            let read = reader.readings(|| reader.expression(at, now, 0).0);
            is_cut |= read.is_cut;
            for value in read.values.into_iter().flatten() {
                add(value, false);
            }
        }
    }
    CallTargets {
        paths,
        limit_reached: is_cut || reader.work.get() == 0,
    }
}

/// A path as far as the code spells it out.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Value {
    path: String,
    /// False when part of the path, or which binding applies, is unknown.
    certain: bool,
    /// True when something unread follows `path`.
    has_unread_tail: bool,
    /// True after `.resolve()` or `os.path.abspath`, for example. The parent of
    /// `.` is then the real parent folder.
    is_absolute: bool,
    /// True after `.absolute()`, which keeps each `..`. The parent of `a/..`
    /// is then `a`.
    keeps_dot_dots: bool,
    /// True when Python has expanded the leading `~`. A join then starts over
    /// from it, as from any absolute path.
    expands_home: bool,
    /// How much of `path` Python has followed links in. The parent of a longer
    /// path is only its text without the last part.
    resolved_len: usize,
    /// How much of `path` ends in a `..` that `parent()` added. That `..` is a
    /// real step up, never a literal that `.absolute()` kept.
    climbed_len: usize,
    /// True when only the forms of ADR 0976 name this path. INVARIANT: Such a
    /// folder needs a real find, never an unfinished search.
    is_new_reading: bool,
}

impl Value {
    fn read(path: String) -> Self {
        Self {
            path,
            certain: true,
            has_unread_tail: false,
            is_absolute: false,
            keeps_dot_dots: false,
            expands_home: false,
            resolved_len: 0,
            climbed_len: 0,
            is_new_reading: false,
        }
    }

    /// The value as one that a name may have, beside the one it surely has.
    fn in_doubt(mut self) -> Self {
        self.certain = false;
        self.is_new_reading = true;
        self
    }

    fn with_home_expanded(mut self) -> Self {
        self.expands_home |= self.path.starts_with('~');
        self
    }

    fn made_absolute_lexically(mut self) -> Self {
        self.is_absolute = true;
        self.keeps_dot_dots = true;
        self
    }

    /// A resolved path ends in a name, never in `/`, unless it is the root.
    fn made_absolute(mut self, follows_links: bool) -> Self {
        self.is_absolute = true;
        self.keeps_dot_dots = false;
        if follows_links {
            if !self.has_unread_tail {
                let name_end = self.path.trim_end_matches('/').len().max(1);
                self.path.truncate(name_end);
            }
            self.resolved_len = self.path.len();
        }
        self
    }

    /// True when the last name is the resolved last name with text glued on.
    /// This reader cannot spell that name, but knows its real folder. pathlib
    /// drops a trailing `/` and `/.`, so they leave the name as it is.
    fn ends_in_name_glued_onto_resolved(&self) -> bool {
        let Some(mut glued) = self.path.get(self.resolved_len..) else {
            return false;
        };
        loop {
            let trimmed = glued.trim_end_matches('/');
            let trimmed = trimmed.strip_suffix("/.").unwrap_or(trimmed);
            if trimmed == glued {
                break;
            }
            glued = trimmed;
        }
        self.resolved_len > 0 && !glued.is_empty() && !glued.contains('/')
    }

    /// `os.path.normpath(self)`, which drops each `name/..` as text, so the
    /// filesystem never follows a link in `name`. Every `..` it keeps is a real
    /// step up, so none is a literal that `.absolute()` kept. A leading `~`
    /// that Python expanded stays, and so does the part Python resolved. A `..`
    /// right after that part stays too: its real parent is also its parent as
    /// text.
    fn normalized(mut self) -> Self {
        let Some((resolved, tail)) = self.path.split_at_checked(self.resolved_len) else {
            return self;
        };
        if self.has_unread_tail {
            return self;
        }
        if !resolved.is_empty() {
            // INVARIANT: Text glued onto the resolved last name makes a name
            // in the real folder `resolved/..`. Only a `..` after it drops it.
            let relative = if tail.is_empty() || tail.starts_with('/') {
                tail.trim_start_matches('/').to_string()
            } else {
                format!("../{UNSPELLED}{tail}")
            };
            let tail = Self::read(relative).normalized();
            if tail.path.contains(UNSPELLED) {
                return self;
            }
            self.path = match tail.path.as_str() {
                "." => resolved.to_string(),
                tail => format!("{}/{tail}", resolved.trim_end_matches('/')),
            };
            self.climbed_len = 0;
            self.keeps_dot_dots = false;
            return self;
        }
        let rooted = self.path.starts_with('/');
        let home = self.expands_home && self.path.starts_with('~');
        let mut parts: Vec<&str> = Vec::new();
        for part in self.path.split('/') {
            let stays = |parts: &[&str]| parts.last() == Some(&"..") || home && parts.len() == 1;
            match part {
                "" | "." => {}
                ".." if !parts.is_empty() && !stays(&parts) => {
                    parts.pop();
                }
                ".." if rooted && parts.is_empty() => {}
                _ => parts.push(part),
            }
        }
        let joined = parts.join("/");
        self.path = match (rooted, joined.is_empty()) {
            (true, _) => format!("/{joined}"),
            (false, true) => ".".into(),
            (false, false) => joined,
        };
        self.climbed_len = 0;
        self.keeps_dot_dots = false;
        self
    }

    fn with_unread_tail(mut self) -> Self {
        self.certain = false;
        self.has_unread_tail = true;
        self
    }

    /// `self / part`, or `os.path.join(self, part)`. An unread part follows a
    /// `/`, so it never glues onto the last name.
    fn join(self, part: Option<Value>) -> Self {
        if self.has_unread_tail {
            return self;
        }
        let Some(part) = part else {
            return self
                .join(Some(Self::read(String::new())))
                .with_unread_tail();
        };
        if part.path.starts_with('/') || part.is_absolute || part.expands_home {
            return part;
        }
        let path = Path::new(&self.path).join(&part.path);
        self.extended(path.to_string_lossy().into_owned(), &part)
    }

    /// `self + part`, on text.
    fn concat(self, part: Option<Value>) -> Self {
        if self.has_unread_tail {
            return self;
        }
        let Some(part) = part else {
            return self.with_unread_tail();
        };
        let path = format!("{}{}", self.path, part.path);
        self.extended(path, &part)
    }

    fn extended(self, path: String, part: &Value) -> Self {
        if path.len() > MAX_PATH_LEN {
            return self.with_unread_tail();
        }
        Self {
            path,
            certain: self.certain && part.certain,
            has_unread_tail: part.has_unread_tail,
            is_absolute: self.is_absolute,
            keeps_dot_dots: self.keeps_dot_dots,
            expands_home: self.expands_home,
            resolved_len: self.resolved_len,
            climbed_len: self.climbed_len,
            is_new_reading: self.is_new_reading || part.is_new_reading,
        }
    }

    /// A name glued onto the resolved last name has the real folder as parent,
    /// whatever unread text follows it. An unread tail after any other `/` is
    /// below the path, so the path is its parent. Otherwise the tail is glued
    /// onto the last name, and the parent is that name's folder.
    fn parent(mut self) -> Self {
        if self.ends_in_name_glued_onto_resolved() {
            self.path.truncate(self.resolved_len);
            self.has_unread_tail = false;
        } else if self.has_unread_tail {
            self.has_unread_tail = false;
            if self.path.is_empty() || self.path.ends_with('/') {
                return self;
            }
        }
        let path = Path::new(&self.path);
        let ends_in_literal_dot_dot = path.components().next_back() == Some(Component::ParentDir)
            && self.path.trim_end_matches('/').len() > self.climbed_len;
        let has_no_name =
            path.file_name().is_none() && !(self.keeps_dot_dots && ends_in_literal_dot_dot);
        let needs_folder = self.path.len() <= self.resolved_len || has_no_name;
        let is_home = self.path.starts_with('~')
            && path
                .components()
                .skip(1)
                .all(|part| part == Component::ParentDir);
        if is_home || self.is_absolute && needs_folder {
            self.path = path.join("..").to_string_lossy().into_owned();
            self.climbed_len = self.path.len();
        } else {
            let parent = Path::new(&self.path).parent();
            self.path = match parent.map(|p| p.to_string_lossy().into_owned()) {
                Some(parent) if !parent.is_empty() => parent,
                None if self.path.starts_with('/') => "/".into(),
                _ => ".".into(),
            };
        }
        self
    }

    /// The folder that holds each folder above this path. What follows it is
    /// unread, so the caller must treat it so.
    fn any_folder_above(self) -> Self {
        if self.is_absolute || self.path.starts_with(['/', '~']) {
            return Self::read("/".into()).in_doubt();
        }
        let mut depth = 0usize;
        let mut steps_out = 0usize;
        for part in Path::new(&self.path).components() {
            match part {
                Component::Normal(_) => depth += 1,
                Component::ParentDir if depth == 0 => steps_out += 1,
                Component::ParentDir => depth -= 1,
                _ => {}
            }
        }
        let above = format!("./{}", "../".repeat(steps_out));
        Self::read(above).in_doubt()
    }

    /// `os.path.dirname(self)`: the text before the last `/`. A path without one
    /// has no folder in its text, unless Python made it absolute.
    fn dirname(mut self) -> Self {
        let slash = self.path.rfind('/').filter(|_| !self.has_unread_tail);
        let is_spelled = !self.is_absolute && !self.expands_home;
        let Some(slash) = slash else {
            if is_spelled && !self.has_unread_tail {
                self.path.clear();
                return self;
            }
            return self.parent();
        };
        if !is_spelled && !matches!(&self.path[slash + 1..], "" | ".") {
            return self.parent();
        }
        let head = self.path[..slash].trim_end_matches('/').len();
        self.path.truncate(if head == 0 { slash + 1 } else { head });
        self.climbed_len = self.climbed_len.min(self.path.len());
        self
    }

    /// `self.with_stem(part)`, or `self.with_suffix(part)`. A resolved path may
    /// end in a link, and this reader does not know the name behind it.
    fn renamed(self, part: Option<Value>, changes_stem: bool) -> Self {
        let name = Path::new(&self.path).file_name();
        let name = name.map(|name| name.to_string_lossy().into_owned());
        let (Some(name), Some(part), false) = (name, part, self.has_unread_tail) else {
            return self.with_unread_tail();
        };
        let (stem, suffix) = match name.rfind('.') {
            Some(dot) if dot > 0 && dot + 1 < name.len() => name.split_at(dot),
            _ => (name.as_str(), ""),
        };
        let is_known = self.path.len() > self.resolved_len;
        let mut renamed = if changes_stem {
            part.concat(Some(Self::read(suffix.into())))
        } else {
            Self::read(stem.into()).concat(Some(part))
        };
        renamed.certain &= is_known;
        self.parent().join(Some(renamed))
    }
}

/// Where in the run of the code an expression is read.
#[derive(Clone, Copy)]
struct Moment {
    /// Bindings before this offset have run.
    at: usize,
    /// Reads this binding after `at` instead, for a name that has one.
    later: Option<usize>,
    /// True inside brackets, where a line end does not end the expression.
    grouped: bool,
}

/// One assignment to a name.
struct Binding {
    at: usize,
    /// The block that the name has the value in, from `at` on.
    block: usize,
    /// True for `=`, `+=` and `/=` on a line of its own, which this reader takes
    /// as the value until another one replaces it.
    is_plain: bool,
    choices: Choices,
}

/// The values an expression may have at one place.
#[derive(Clone)]
struct Choices {
    /// The likeliest value, which is `None` when unread, then the doubtful ones.
    values: Vec<Option<Value>>,
    /// True when `values` leaves some out.
    is_cut: bool,
}

impl Choices {
    fn with_no_likeliest() -> Self {
        Self {
            values: vec![None],
            is_cut: false,
        }
    }

    fn all_in_doubt(self) -> Self {
        let mut found = Self::with_no_likeliest();
        found.add_all(&self.values);
        found.is_cut |= self.is_cut;
        found
    }

    fn add_all(&mut self, values: &[Option<Value>]) {
        for value in values.iter().flatten() {
            self.add(value);
        }
    }

    /// INVARIANT: An extra value may ask, and never refuses.
    fn add(&mut self, value: &Value) {
        let value = value.clone().in_doubt();
        if self.values.iter().flatten().any(|known| *known == value) {
            return;
        }
        if self.values.len() >= MAX_VALUES {
            self.is_cut = true;
        } else {
            self.values.push(Some(value));
        }
    }
}

/// The value that one reading of an expression takes for a name.
struct Pick<'a> {
    name: &'a str,
    index: usize,
    choices: Rc<Choices>,
}

struct Reader<'a> {
    code: &'a str,
    /// `None` when a string never ends. Then each earlier value is in doubt.
    blocks: Option<Rc<Blocks>>,
    /// Each assignment to a name, in code order.
    bindings: HashMap<&'a str, Vec<Binding>>,
    /// The most bindings after the current [`Moment`] that one name has.
    later_bindings: Cell<usize>,
    /// The names the current reading met, in that order.
    picks: RefCell<Vec<Pick<'a>>>,
    work: Cell<usize>,
}

/// What follows a path and makes another path of it.
enum Step {
    Parent,
    ExpandsHome,
    Absolute {
        follows_links: bool,
    },
    /// `.parents[n]`, as the number of steps up.
    Climbs(usize),
    /// `.parents[…]` with an index this reader does not follow.
    ClimbsAnywhere,
    /// `.with_name(x)`.
    Beside(Option<Value>),
    Renamed {
        part: Option<Value>,
        is_stem: bool,
    },
    /// `.joinpath(a, b)`.
    Joined(Vec<Option<Value>>),
}

enum Callable {
    /// `Path(a, b)` and `os.path.join(a, b)`.
    Joins,
    /// A call that names the same path as its first argument.
    SamePath,
    /// The same path, with its leading `~` expanded.
    ExpandsHome,
    /// The same path, with each `name/..` dropped as text.
    Normalizes,
    /// The same path, made absolute.
    Absolute { follows_links: bool },
    /// `os.path.dirname(a)`.
    Dirname,
    /// `Path.home()`.
    Home,
    /// `Path.cwd()` and `os.getcwd()`.
    CurrentFolder,
}

fn callable(name: &str) -> Option<Callable> {
    match name {
        "Path" | "pathlib.Path" | "os.path.join" => Some(Callable::Joins),
        "Path.home" | "pathlib.Path.home" => Some(Callable::Home),
        "Path.cwd" | "pathlib.Path.cwd" | "os.getcwd" => Some(Callable::CurrentFolder),
        "os.path.dirname" => Some(Callable::Dirname),
        "str" => Some(Callable::SamePath),
        "os.path.normpath" => Some(Callable::Normalizes),
        "os.path.expanduser" => Some(Callable::ExpandsHome),
        "os.path.abspath" => Some(Callable::Absolute {
            follows_links: false,
        }),
        "os.path.realpath" => Some(Callable::Absolute {
            follows_links: true,
        }),
        _ => None,
    }
}

impl<'a> Reader<'a> {
    fn new(code: &'a str) -> Self {
        Self {
            code,
            blocks: Blocks::read(code).map(Rc::new),
            bindings: HashMap::new(),
            later_bindings: Cell::new(0),
            picks: RefCell::default(),
            work: Cell::new(WORK_BUDGET),
        }
    }

    /// Takes `cost` from the budget. False when the budget has run out.
    fn spend(&self, cost: usize) -> bool {
        self.work.set(self.work.get().saturating_sub(cost));
        self.work.get() > 0
    }

    /// Reads one expression once for each mix of values its names may have.
    fn readings(&self, read: impl Fn() -> Option<Value>) -> Choices {
        let mut found = Choices::with_no_likeliest();
        self.picks.borrow_mut().clear();
        for round in 0.. {
            if round == 0 {
                found.values[0] = read();
            } else if round == MAX_READINGS || !self.spend(WORK_PER_READING) {
                found.is_cut = true;
                break;
            } else if let Some(value) = read() {
                self.spend(value.path.len());
                found.add(&value);
            }
            let mut picks = self.picks.borrow_mut();
            found.is_cut |= picks.iter().any(|pick| pick.choices.is_cut);
            while picks
                .last()
                .is_some_and(|pick| pick.index + 1 >= pick.choices.values.len())
            {
                picks.pop();
            }
            match picks.last_mut() {
                Some(pick) => pick.index += 1,
                None => break,
            }
        }
        found
    }

    fn read_bindings(&mut self, is_code: impl Fn(usize) -> bool) {
        static LINE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?:^|[;\n])[ \t\r]*([A-Za-z_])").unwrap());
        if let Some(blocks) = self.blocks.clone() {
            for statement in &blocks.statements {
                self.read_statement(statement);
            }
            return;
        }
        for found in LINE.captures_iter(self.code) {
            let at = found.get(1).unwrap().start();
            if is_code(at) {
                self.read_statement(&Statement::in_module(at));
            }
        }
    }

    fn read_statement(&mut self, statement: &Statement) {
        static ASSIGN: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"^([A-Za-z_]\w*)[ \t]*(?:([+/]?)|(:)[^=\n;#]*)=").unwrap()
        });
        let code = self.code;
        if let Some(body) = &statement.body {
            return self.read_header(statement.at, body);
        }
        let Some(found) = ASSIGN.captures(&code[statement.at..]) else {
            return;
        };
        let at = statement.at + found[0].len();
        if code[at..].starts_with('=') {
            return;
        }
        let name = found.get(1).unwrap().as_str();
        let operator = found.get(2).map_or("", |operator| operator.as_str());
        let now = Moment {
            at: statement.at,
            later: None,
            grouped: false,
        };
        let mut read = self.readings(|| {
            let value = self.expression(at, now, 0).0;
            match operator {
                "+" => Some(self.lookup(name, now)?.concat(value)),
                "/" => Some(self.lookup(name, now)?.join(value)),
                _ => value.or_else(|| self.lookup_in_doubt(name, now)),
            }
        });
        if found.get(3).is_some() {
            if let Some(value) = &mut read.values[0] {
                value.is_new_reading = true;
            }
        }
        let is_plain = !statement.follows_colon;
        if !is_plain {
            read = read.all_in_doubt();
        }
        self.bind(name, statement.at, statement.block, is_plain, read);
    }

    /// Reads the names that `for … in […]` and `with … as …` assign.
    fn read_header(&mut self, at: usize, body: &Body) {
        static FOR: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"^for[ \t]+([A-Za-z_]\w*)[ \t]+in[ \t]*[\[({]").unwrap()
        });
        static AS: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"\bas[ \t]+([A-Za-z_]\w*)[ \t]*(?:[,)]|$)").unwrap()
        });
        let code = self.code;
        let header = &code[at..body.colon];
        let now = Moment {
            at,
            later: None,
            grouped: true,
        };
        if let Some(found) = FOR.captures(header) {
            let name = found.get(1).unwrap().as_str();
            let mut listed = Choices::with_no_likeliest();
            let mut item = at + found[0].len();
            loop {
                item = self.skip_space(item, true);
                if code[item..].starts_with([']', ')', '}']) {
                    break;
                }
                let read = self.readings(|| {
                    let value = self.expression(item, now, 0).0;
                    value.or_else(|| self.lookup_in_doubt(name, now))
                });
                listed.add_all(&read.values);
                listed.is_cut |= read.is_cut;
                match self.skip_unread(item) {
                    Some(end) if code[end..].starts_with(',') => item = end + 1,
                    _ => break,
                }
            }
            self.bind(name, at, body.block, false, listed);
        } else if header.starts_with("with") {
            let mut item = at + "with".len();
            for found in AS.captures_iter(header) {
                let read = self.readings(|| self.expression(item, now, 0).0);
                item = at + found.get(0).unwrap().end();
                if read.values.iter().any(Option::is_some) {
                    let name = found.get(1).unwrap().as_str();
                    self.bind(name, at, body.block, false, read.all_in_doubt());
                }
            }
        }
    }

    fn bind(&mut self, name: &'a str, at: usize, block: usize, is_plain: bool, choices: Choices) {
        self.bindings.entry(name).or_default().push(Binding {
            at,
            block,
            is_plain,
            choices,
        });
    }

    fn lookup(&self, name: &'a str, now: Moment) -> Option<Value> {
        let mut picks = self.picks.borrow_mut();
        if let Some(pick) = picks.iter().find(|pick| pick.name == name) {
            return pick.choices.values[pick.index].clone();
        }
        let choices = Rc::new(self.choices(name, now));
        let value = choices.values[0].clone();
        picks.push(Pick {
            name,
            index: 0,
            choices,
        });
        value
    }

    /// INVARIANT: An unread new value keeps the old one in doubt.
    fn lookup_in_doubt(&self, name: &'a str, now: Moment) -> Option<Value> {
        let before = self.lookup(name, now)?;
        Some(Value {
            certain: false,
            ..before
        })
    }

    /// Each value `name` may have at `now`.
    fn choices(&self, name: &str, now: Moment) -> Choices {
        let mut found = Choices::with_no_likeliest();
        let Some(bindings) = self.bindings.get(name) else {
            return found;
        };
        let (earlier, later) =
            bindings.split_at(bindings.partition_point(|binding| binding.at < now.at));
        self.later_bindings
            .set(self.later_bindings.get().max(later.len()));
        let here = self
            .blocks
            .as_deref()
            .map(|blocks| (blocks, blocks.block_at(now.at)));
        if let Some(binding) = now.later.and_then(|index| later.get(index)) {
            let is_seen = binding.is_plain
                || here.is_none_or(|(blocks, block)| blocks.is_in_scope(binding.block, block));
            return if is_seen {
                binding.choices.clone()
            } else {
                found
            };
        }
        let mut has_likeliest = false;
        let mut is_last_plain = true;
        // Each later binding that replaces the ones before it in its block.
        let mut replacing: Vec<(usize, usize)> = Vec::new();
        for binding in earlier.iter().rev() {
            if !self.spend(1 + replacing.len()) {
                found.is_cut = true;
                break;
            }
            let is_last = binding.is_plain && std::mem::take(&mut is_last_plain);
            let mut is_likeliest = binding.is_plain && !has_likeliest;
            let mut surely_ran = false;
            if let Some((blocks, block)) = here {
                let is_in_scope = blocks.is_in_scope(binding.block, block);
                let exclusive = blocks.exclusive(binding.block, block);
                let is_replaced = replacing.iter().any(|&by| {
                    blocks.is_around(by.1, binding.block)
                        && !blocks
                            .may_skip((binding.at, binding.block), by, |cost| self.spend(cost))
                });
                if exclusive == Exclusive::Always || is_replaced || !is_in_scope && !is_last {
                    continue;
                }
                if is_in_scope {
                    replacing.push((binding.at, binding.block));
                }
                is_likeliest &= exclusive == Exclusive::No;
                surely_ran = blocks.is_around(binding.block, block);
            }
            let values = &binding.choices.values;
            if is_likeliest {
                has_likeliest = true;
                found.values[0].clone_from(&values[0]);
                found.add_all(&values[1..]);
            } else {
                found.add_all(values);
            }
            found.is_cut |= binding.choices.is_cut;
            if surely_ran || found.is_cut {
                break;
            }
        }
        found
    }

    /// The path the expression at `at` names, and where its reading ended.
    /// `None` when even its start is unread.
    fn expression(&self, at: usize, now: Moment, nesting: usize) -> (Option<Value>, usize) {
        if nesting > MAX_NESTING || !self.spend(WORK_PER_READING) {
            return (None, at);
        }
        let Some((mut value, mut at)) = self.term(at, now, nesting) else {
            return (None, at);
        };
        loop {
            at = self.skip_space(at, now.grouped);
            let rest = &self.code[at..];
            let ends = if now.grouped {
                rest.is_empty() || rest.starts_with([',', ')', ']', '}'])
            } else {
                rest.is_empty() || rest.starts_with(['\n', '\r', ';', '#'])
            };
            if ends || self.word_is(at, "as") {
                return (Some(value), at);
            }
            let joins = rest.starts_with('/') && !rest.starts_with("//");
            if !joins && !rest.starts_with('+') {
                return (Some(value.with_unread_tail()), at);
            }
            let Some((part, end)) = self.term(at + 1, now, nesting) else {
                let value = if joins {
                    value.join(None)
                } else {
                    value.with_unread_tail()
                };
                return (Some(value), at);
            };
            value = if joins {
                value.join(Some(part))
            } else {
                value.concat(Some(part))
            };
            at = end;
        }
    }

    /// One operand with its `.parent` and `.resolve()` steps, and its end.
    fn term(&self, at: usize, now: Moment, nesting: usize) -> Option<(Value, usize)> {
        let at = self.skip_space(at, now.grouped);
        let (mut value, mut at) = if self.code[at..].starts_with('(') {
            let inside = Moment {
                grouped: true,
                ..now
            };
            let (value, end) = self.expression(at + 1, inside, nesting + 1);
            (value?, self.group_end(end)?)
        } else if let Some((text, end)) = self.literal(at, now.grouped) {
            (Value::read(text), end)
        } else {
            self.name_or_call(at, now, nesting)?
        };
        while let Some((step, end)) = self.step(at, now, nesting) {
            let is_new = !matches!(
                step,
                Step::Parent | Step::ExpandsHome | Step::Absolute { .. }
            );
            value = match step {
                Step::Parent => value.parent(),
                Step::ExpandsHome => value.with_home_expanded(),
                Step::Absolute { follows_links } if follows_links => value.made_absolute(true),
                Step::Absolute { .. } => value.made_absolute_lexically(),
                Step::Climbs(steps) => {
                    self.spend(steps * value.path.len());
                    (0..steps).fold(value, |value, _| value.parent())
                }
                Step::ClimbsAnywhere => value.any_folder_above(),
                Step::Beside(name) => value.parent().join(name),
                Step::Renamed { part, is_stem } => value.renamed(part, is_stem),
                Step::Joined(parts) => parts.into_iter().fold(value, Value::join),
            };
            value.is_new_reading |= is_new;
            at = end;
        }
        Some((value, at))
    }

    fn name_or_call(&self, at: usize, now: Moment, nesting: usize) -> Option<(Value, usize)> {
        let starts_name =
            |at: usize| self.code[at..].starts_with(|c: char| c == '_' || c.is_alphabetic());
        if !starts_name(at) {
            return None;
        }
        let name_end = guard::python_word_end(self.code, at);
        let mut end = name_end;
        while self.code[end..].starts_with('.') && starts_name(end + 1) {
            end = guard::python_word_end(self.code, end + 1);
        }
        let open = self.skip_space(end, now.grouped);
        if self.code[open..].starts_with('(') {
            if let Some(callable) = callable(&self.code[at..end]) {
                return self.call(callable, open + 1, now, nesting);
            }
        }
        if self.code[name_end..].starts_with(['(', '\'', '"']) {
            return None;
        }
        let code = self.code;
        Some((self.lookup(&code[at..name_end], now)?, name_end))
    }

    /// The path a [`Callable`] returns, for arguments that start at `at`.
    fn call(
        &self,
        callable: Callable,
        at: usize,
        now: Moment,
        nesting: usize,
    ) -> Option<(Value, usize)> {
        let (parts, end) = self.arguments(at, now, nesting)?;
        let mut parts = parts.into_iter();
        let Some(first) = parts.next() else {
            let mut value = match callable {
                Callable::Joins => return Some((Value::read(".".into()), end)),
                Callable::Home => Value::read("~".into()).with_home_expanded(),
                Callable::CurrentFolder => Value::read(".".into()).made_absolute(true),
                _ => return None,
            };
            value.is_new_reading = true;
            return Some((value, end));
        };
        let mut value = first?;
        if matches!(callable, Callable::Joins) {
            value = parts.fold(value, Value::join);
        }
        value = match callable {
            Callable::Absolute {
                follows_links: false,
            } => value.normalized().made_absolute(false),
            Callable::Absolute {
                follows_links: true,
            } => value.made_absolute(true),
            Callable::ExpandsHome => value.with_home_expanded(),
            Callable::Normalizes => value.normalized(),
            Callable::Dirname => Value {
                is_new_reading: true,
                ..value.dirname()
            },
            Callable::Joins | Callable::SamePath => value,
            Callable::Home | Callable::CurrentFolder => return None,
        };
        Some((value, end))
    }

    /// A string, or several side by side. An f-string or bytes is unread, and
    /// so is one with an escape whose text is not known here.
    fn literal(&self, at: usize, grouped: bool) -> Option<(String, usize)> {
        let mut text = String::new();
        let mut end = None;
        let mut at = at;
        while let Some((raw, after)) = operations::python_literal_raw(self.code, at, true) {
            if self.code[at..].starts_with(['r', 'R']) {
                text.push_str(raw);
            } else {
                let (decoded, complete) = operations::decode_simple_escapes(raw);
                if !complete {
                    return None;
                }
                text.push_str(&decoded);
            }
            end = Some(after);
            at = self.skip_space(after, grouped);
        }
        Some((text, end?))
    }

    /// The [`Step`] at `at`, and its end.
    fn step(&self, at: usize, now: Moment, nesting: usize) -> Option<(Step, usize)> {
        let dot = self.skip_space(at, now.grouped);
        if !self.code[dot..].starts_with('.') {
            return None;
        }
        let end = guard::python_word_end(self.code, dot + 1);
        let name = &self.code[dot + 1..end];
        match self.code[end..].chars().next() {
            Some('(') => {
                let absolute = |follows_links| Some(Step::Absolute { follows_links });
                let plain = match name {
                    "expanduser" => Some(Step::ExpandsHome),
                    "resolve" => absolute(true),
                    "absolute" => absolute(false),
                    _ => None,
                };
                if let Some(step) = plain {
                    return Some((step, self.group_end(end + 1)?));
                }
                if !matches!(name, "with_name" | "with_stem" | "with_suffix" | "joinpath") {
                    return None;
                }
                let (mut parts, end) = self.arguments(end + 1, now, nesting)?;
                let step = match name {
                    "joinpath" => Step::Joined(parts),
                    "with_name" => Step::Beside(parts.pop()?),
                    _ => Step::Renamed {
                        part: parts.pop()?,
                        is_stem: name == "with_stem",
                    },
                };
                Some((step, end))
            }
            Some('[') if name == "parents" => Some(match self.plain_index(end + 1) {
                Some((index, end)) => (Step::Climbs(index + 1), end),
                // INVARIANT: The `[` stays, so what follows counts as unread.
                None => (Step::ClimbsAnywhere, end),
            }),
            _ => (name == "parent").then_some((Step::Parent, end)),
        }
    }

    /// The number before the `]` that closes an index, and the end of that.
    fn plain_index(&self, at: usize) -> Option<(usize, usize)> {
        let at = self.skip_space(at, true);
        let end = guard::python_word_end(self.code, at);
        let index = self.code[at..end].parse().ok();
        let close = self.skip_space(end, true);
        let index = index.filter(|index| *index < MAX_CLIMB)?;
        self.code[close..]
            .starts_with(']')
            .then_some((index, close + 1))
    }

    /// Each argument from `at` on, and the end of the call.
    fn arguments(
        &self,
        mut at: usize,
        now: Moment,
        nesting: usize,
    ) -> Option<(Vec<Option<Value>>, usize)> {
        let now = Moment {
            grouped: true,
            ..now
        };
        let mut parts = Vec::new();
        loop {
            at = self.skip_space(at, true);
            if self.code[at..].starts_with(')') {
                return Some((parts, at + 1));
            }
            let (part, end) = self.expression(at, now, nesting + 1);
            parts.push(part);
            at = self.skip_unread(end)?;
            if self.code[at..].starts_with(',') {
                at += 1;
            } else if !self.code[at..].starts_with(')') {
                return None;
            }
        }
    }

    /// Past spaces, and past line ends and comments when `grouped`.
    fn skip_space(&self, at: usize, grouped: bool) -> usize {
        let mut rest = &self.code[at..];
        if !grouped {
            rest = rest.trim_start_matches([' ', '\t']);
        } else {
            rest = rest.trim_start();
            while let Some(comment) = rest.strip_prefix('#') {
                rest = comment
                    .find('\n')
                    .map_or("", |end| comment[end..].trim_start());
            }
        }
        self.code.len() - rest.len()
    }

    /// Past the `)` that closes the group `at` is in.
    fn group_end(&self, mut at: usize) -> Option<usize> {
        loop {
            at = self.skip_unread(at)?;
            if self.code[at..].starts_with(')') {
                return Some(at + 1);
            }
            at += 1;
        }
    }

    fn word_is(&self, at: usize, word: &str) -> bool {
        self.code[at..].starts_with(word)
            && guard::python_word_end(self.code, at) == at + word.len()
    }

    /// The `,` or closing bracket that ends the argument `at` is in. `None` when nothing
    /// closes it or the budget ran out.
    fn skip_unread(&self, at: usize) -> Option<usize> {
        let mut i = at;
        let mut open = 0usize;
        while let Some(c) = self.code[i..].chars().next() {
            let from = i;
            match c {
                ',' | ')' | ']' | '}' if open == 0 => return Some(i),
                '(' | '[' | '{' => open += 1,
                ')' | ']' | '}' => open = open.saturating_sub(1),
                '#' => i += self.code[i..].find('\n')?,
                '\'' | '"' => i = guard::python_string_end(self.code, i, "")?,
                _ if c == '_' || c.is_alphanumeric() => {
                    let end = guard::python_word_end(self.code, i);
                    let word = &self.code[i..end];
                    let is_prefix = self.code[end..].starts_with(['\'', '"'])
                        && guard::is_python_string_prefix(word);
                    i = if is_prefix {
                        guard::python_string_end(self.code, end, word)?
                    } else {
                        end
                    };
                }
                _ => {}
            }
            if i == from {
                i += c.len_utf8();
            }
            if !self.spend(i - from) {
                return None;
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unread_start_names_no_target() {
        for argument in [
            "folder",
            "make('my-workspace')",
            "f'{x}'",
            "*args",
            "b / 'my-workspace'",
            "",
        ] {
            assert!(
                call_targets(&format!("shutil.rmtree({argument})"))
                    .paths
                    .is_empty(),
                "{argument}"
            );
        }
        assert!(call_targets("shutil.rmtree(").paths.is_empty());
    }

    #[test]
    fn generated_code_stays_within_the_budget() {
        let doubled = format!("p = 'x'\n{}shutil.rmtree(p)", "p = p + p\n".repeat(200));
        assert!(!call_targets(&doubled).limit_reached);
        let nested = format!("shutil.rmtree({}", "Path(".repeat(50_000));
        assert!(call_targets(&nested).paths.is_empty());
        let mut calls: String = (0..2_000).map(|n| format!("rmtree(p / '{n}')\n")).collect();
        calls.push_str(
            &(0..2_000)
                .map(|n| format!("p = '{n}'\n"))
                .collect::<String>(),
        );
        assert!(call_targets(&calls).limit_reached);
    }

    #[test]
    fn many_values_ask_only_where_the_delete_reads_them() {
        let branches = |name: &str, count: usize| -> String {
            (0..count)
                .map(|n| format!("if x{n}:\n    {name} += '{n}'\n"))
                .collect()
        };
        let used = format!("p = 'x'\n{}shutil.rmtree(p)", branches("p", 40));
        assert!(call_targets(&used).limit_reached);
        let other = format!("m = 'x'\n{}shutil.rmtree('build')", branches("m", 40));
        assert!(!call_targets(&other).limit_reached);
        let few = format!("p = 'x'\n{}shutil.rmtree(p)", branches("p", 3));
        let few = call_targets(&few);
        assert_eq!((few.paths.len(), few.limit_reached), (8, false));
    }

    #[test]
    fn generated_branches_and_loops_are_read_quickly() {
        let started = std::time::Instant::now();
        let functions: String = (0..3_000)
            .map(|n| format!("def f{n}():\n    for p in [a, 'b']:\n        if p: break\n"))
            .collect();
        let nested: String = (0..300)
            .map(|n| format!("{}if a:\n{}p = 'x{n}'\n", " ".repeat(n), " ".repeat(n + 1)))
            .collect();
        let exits = format!(
            "for d in r:\n{}    p = 'y'\n",
            "    if d:\n        p = p + 'x'\n        continue\n".repeat(3_000)
        );
        for code in [functions, nested, exits] {
            call_targets(&format!("{code}shutil.rmtree(p)"));
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn an_earlier_value_counts_when_the_blocks_cannot_be_read() {
        let code = "p = 'a'\np = 'b'\nprint(f\"{c['n']}\")\nshutil.rmtree(p)";
        let found = call_targets(code);
        let paths: Vec<_> = found.paths.iter().map(|t| (&*t.path, t.certain)).collect();
        assert_eq!(paths, [("b", false), ("a", false)]);
    }
}

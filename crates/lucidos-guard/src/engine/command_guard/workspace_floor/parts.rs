//! The loops, branches, groups and subshells a script has open, segment by
//! segment, and where the first command of each segment starts.

use super::live_segments::LiveSegment;
use crate::engine::command_guard as guard;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    If,
    Loop,
    /// A `case` where its `in` or a pattern comes next.
    Patterns,
    /// A `case` inside one of its branches.
    Branch,
    Group,
    Subshell,
    /// A `(` where no command starts: an array, a pattern or arithmetic. Its
    /// words are no keywords.
    Words,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Opened(Part),
    /// The innermost open part ended.
    Closed(Part),
    /// The innermost open part went on to its next branch.
    NextBranch,
}

/// What stands before the first command of a segment.
#[derive(Default)]
pub(super) enum Lead {
    #[default]
    Nothing,
    /// A `case` pattern or a function header without a name ends at this byte.
    Until(usize),
    /// The header of the function `name` ends at byte `body`.
    Function { name: String, body: usize },
}

/// What one segment does to the open parts.
#[derive(Default)]
pub(super) struct Changes {
    /// The changes before the first command of the segment.
    pub(super) before: Vec<Change>,
    pub(super) after: Vec<Change>,
    /// True when a `!` stands before that command.
    pub(super) negated: bool,
    pub(super) lead: Lead,
    /// Where the segment holds one command after another: the bytes between
    /// them, which are a `;;`. In `(ls) done` there are none.
    pub(super) cuts: Vec<Range<usize>>,
}

impl Changes {
    pub(super) fn all(&self) -> impl Iterator<Item = Change> + '_ {
        self.before.iter().chain(&self.after).copied()
    }
}

/// The parts still open after the segments read so far.
#[derive(Clone, Default)]
pub(super) struct OpenParts(Vec<Part>);

impl OpenParts {
    pub(super) fn count(&self) -> usize {
        self.0.len()
    }

    /// True where a `case` takes its next pattern.
    pub(super) fn in_patterns(&self) -> bool {
        self.0.last() == Some(&Part::Patterns)
    }

    pub(super) fn read(&mut self, segment: &LiveSegment) -> Changes {
        let mut reader = Reader {
            can_start: self.0.last() != Some(&Part::Words),
            parts: &mut self.0,
            arithmetic_tests_left: 64,
            names_function: false,
            in_case_head: false,
            in_command: false,
            head: None,
            changes: Changes::default(),
        };
        reader.segment(&segment.text, segment.piped);
        if segment.ends_branch {
            reader.end_branch();
        }
        reader.changes
    }
}

struct Reader<'a> {
    parts: &'a mut Vec<Part>,
    arithmetic_tests_left: usize,
    /// True where the shell would read a keyword.
    can_start: bool,
    /// True when the next word is the name after `function`.
    names_function: bool,
    /// True between `case` and its `in`.
    in_case_head: bool,
    /// True once the first command of the segment began.
    in_command: bool,
    /// The first word of the command being read, until a second one comes.
    head: Option<String>,
    changes: Changes,
}

impl Reader<'_> {
    fn segment(&mut self, segment: &str, piped: bool) {
        let mut spans = guard::substitution_spans(segment).into_iter().peekable();
        let mut word = Word::default();
        let mut quote: Option<char> = None;
        let mut before = ' ';
        let mut at = 0;
        while let Some(c) = segment[at..].chars().next() {
            let start = at;
            let next = at + c.len_utf8();
            let last = std::mem::replace(&mut before, c);
            while spans.next_if(|span| span.whole.start < at).is_some() {}
            if let Some(span) = spans.next_if(|span| span.whole.start == at) {
                at = span.whole.end;
                word.obscure(start);
                continue;
            }
            let rest = &segment[next..];
            at = next;
            match (quote, c) {
                (Some(q), _) if c == q => quote = None,
                (None | Some('"'), '\\') => {
                    let escaped = rest.chars().next();
                    at += escaped.map_or(0, char::len_utf8);
                    if quote.is_some() || escaped != Some('\n') {
                        word.obscure(start);
                    }
                }
                (Some(_), _) => {}
                (None, '\'' | '"') => {
                    quote = Some(c);
                    word.obscure(start);
                }
                (None, '$') if rest.starts_with('{') => {
                    word.obscure(start);
                    let close = guard::matching_close_checked(segment, next + 1, b'{', b'}');
                    at = close.map_or(next + 1, |close| close + 1);
                }
                (None, c) if c.is_whitespace() || "();&|<>".contains(c) => {
                    self.word(std::mem::take(&mut word), segment, start, piped);
                    match c {
                        '(' if rest.trim_start().starts_with(')') => {
                            at = segment.len() - rest.trim_start().len() + 1;
                            self.empty_parens(last, &segment[..start], at);
                        }
                        '(' if self.parts.last() == Some(&Part::Patterns)
                            && (last.is_whitespace() || last == '|') => {}
                        '(' if self.can_start
                            && self.parts.last() != Some(&Part::Patterns)
                            && !self.is_arithmetic(segment, next) =>
                        {
                            self.open(Part::Subshell)
                        }
                        '(' => self.open(Part::Words),
                        ')' => self.close_paren(next),
                        '<' | '>' => self.can_start = false,
                        '&' | '|' if matches!(last, '<' | '>') || rest.starts_with('>') => {}
                        ';' if rest.starts_with([';', '&', '|'])
                            && self.parts.last() != Some(&Part::Words) =>
                        {
                            at += if rest.starts_with(";&") { 2 } else { 1 };
                            self.end_branch();
                            self.changes.cuts.push(start..at);
                        }
                        ';' | '&' | '|' | '\n' => {
                            self.can_start = self.parts.last() != Some(&Part::Words);
                        }
                        _ => {}
                    }
                }
                (None, _) => word.push(c, start),
            }
        }
        self.word(word, segment, segment.len(), piped);
    }

    /// Reads one word, which ends at byte `end`.
    fn word(&mut self, word: Word, segment: &str, end: usize, piped: bool) {
        let Some(start) = word.start else {
            return;
        };
        let raw = &segment[start..end];
        let plain = word.plain;
        let word = word.text.as_str();
        if std::mem::take(&mut self.names_function) && !(plain && word == "{") {
            return self.lead(Lead::Function {
                name: function_name(raw),
                body: end,
            });
        }
        if self.in_case_head && plain && word == "in" {
            self.in_case_head = false;
            self.can_start = true;
            return;
        }
        if !self.can_start {
            self.head = None;
            return;
        }
        if self.parts.last() == Some(&Part::Patterns) {
            if plain && word == "esac" {
                self.close(&[Part::Patterns]);
            }
            return;
        }
        let rest = segment[end..].trim_start();
        let is_pattern = rest.starts_with([')', '|']) || rest.is_empty() && piped;
        let opened = match word {
            _ if !plain => None,
            "if" => Some(Part::If),
            "for" | "select" | "while" | "until" => Some(Part::Loop),
            "case" => Some(Part::Patterns),
            "{" => Some(Part::Group),
            _ => None,
        };
        if let Some(part) = opened.filter(|_| !is_pattern) {
            self.open(part);
            self.can_start = !matches!(word, "for" | "select" | "case");
            self.in_case_head = part == Part::Patterns;
            return;
        }
        let is_keyword = matches!(
            word,
            "then" | "do" | "else" | "elif" | "fi" | "done" | "esac" | "}"
        );
        if self.in_command && plain && is_keyword {
            self.changes.cuts.push(start..start);
            self.in_command = false;
        }
        match word {
            _ if !plain || opened.is_some() => self.command(raw),
            "else" | "elif" => {
                if self.parts.last() == Some(&Part::If) {
                    self.change(Change::NextBranch);
                }
            }
            "fi" => self.close(&[Part::If]),
            "done" => self.close(&[Part::Loop]),
            "esac" => self.close(&[Part::Patterns, Part::Branch]),
            "}" => self.close(&[Part::Group]),
            "!" => self.changes.negated |= !self.in_command,
            "then" | "do" | "time" => {}
            "function" => {
                self.command(raw);
                self.names_function = true;
            }
            _ => self.command(raw),
        }
    }

    /// Reads a `()` after the text `before` and its last character `last`, up
    /// to byte `end`. It ends a function header, or it is a list as in `L=()`.
    fn empty_parens(&mut self, last: char, before: &str, end: usize) {
        if last == '=' {
            return;
        }
        if let Lead::Function { body, .. } = &mut self.changes.lead {
            if before[*body..].trim().is_empty() {
                *body = end;
                return;
            }
        }
        match self.head.take() {
            Some(head) => self.lead(Lead::Function {
                name: function_name(&head),
                body: end,
            }),
            None if !self.in_command => self.lead(Lead::Until(end)),
            None => {}
        }
    }

    /// Notes that all read so far only leads up to a command. A function keeps
    /// its header, since what follows is its body.
    fn lead(&mut self, lead: Lead) {
        if !matches!(self.changes.lead, Lead::Function { .. }) {
            self.changes.lead = lead;
        }
        self.head = None;
        self.in_command = false;
        self.can_start = true;
        let mut after = std::mem::take(&mut self.changes.after);
        self.changes.before.append(&mut after);
    }

    /// Reads a `;;`, after which a `case` takes its next pattern.
    fn end_branch(&mut self) {
        if let Some(part @ Part::Branch) = self.parts.last_mut() {
            *part = Part::Patterns;
        }
        self.can_start = true;
    }

    /// True when the `(` before `after` opens `((...))`. A test scans the rest.
    fn is_arithmetic(&mut self, segment: &str, after: usize) -> bool {
        let tested = segment[after..].starts_with('(') && self.arithmetic_tests_left > 0;
        self.arithmetic_tests_left -= usize::from(tested);
        tested
            && guard::matching_close_checked(segment, after + 1, b'(', b')')
                .is_some_and(|inner| segment[inner + 1..].starts_with(')'))
    }

    fn command(&mut self, head: &str) {
        self.head = Some(head.to_string());
        self.in_command = true;
        self.can_start = false;
    }

    fn change(&mut self, change: Change) {
        if self.in_command {
            self.changes.after.push(change);
        } else {
            self.changes.before.push(change);
        }
    }

    fn open(&mut self, part: Part) {
        self.can_start &= part != Part::Words;
        self.parts.push(part);
        self.change(Change::Opened(part));
    }

    /// Closes the innermost of `parts` and all it holds. A keyword never closes
    /// a part from inside a `(` or a `case`, so there it is a pattern or a name.
    fn close(&mut self, parts: &[Part]) {
        let walls = [Part::Subshell, Part::Words, Part::Patterns, Part::Branch];
        let stops = |open: &Part| parts.contains(open) || walls.contains(open);
        if let Some(at) = self.parts.iter().rposition(stops) {
            if parts.contains(&self.parts[at]) {
                self.close_down_to(at);
            }
        }
    }

    /// Reads the `)` that ends at byte `end`. Inside a `case` with no `(` of its
    /// own it ends a pattern.
    fn close_paren(&mut self, end: usize) {
        let owners = [Part::Subshell, Part::Words, Part::Patterns, Part::Branch];
        self.can_start = true;
        let Some(at) = self.parts.iter().rposition(|open| owners.contains(open)) else {
            return;
        };
        match self.parts[at] {
            Part::Patterns | Part::Branch if at + 1 < self.parts.len() => {}
            Part::Patterns | Part::Branch => {
                self.parts[at] = Part::Branch;
                self.lead(Lead::Until(end));
                self.change(Change::NextBranch);
            }
            part => {
                self.close_down_to(at);
                self.can_start =
                    part == Part::Subshell || self.parts.last() == Some(&Part::Patterns);
            }
        }
    }

    fn close_down_to(&mut self, count: usize) {
        while self.parts.len() > count {
            if let Some(part) = self.parts.pop() {
                self.change(Change::Closed(part));
            }
        }
    }
}

/// The word being read, with only its plain characters in `text`.
struct Word {
    text: String,
    start: Option<usize>,
    /// True when nothing in it is quoted or expanded.
    plain: bool,
}

impl Default for Word {
    fn default() -> Self {
        Self {
            text: String::new(),
            start: None,
            plain: true,
        }
    }
}

impl Word {
    fn push(&mut self, c: char, at: usize) {
        self.start.get_or_insert(at);
        self.text.push(c);
    }

    fn obscure(&mut self, at: usize) {
        self.start.get_or_insert(at);
        self.plain = false;
    }
}

/// The function `word` names, in the form [`guard::head_candidates`] gives the
/// first word of a command.
fn function_name(word: &str) -> String {
    guard::normalized_head(word).to_string()
}

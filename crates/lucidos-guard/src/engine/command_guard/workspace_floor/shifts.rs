//! What each `shift` and `set` in a script does to the arguments after it.

use super::arguments::View;
use super::flow::redirect_may_fail;
use super::live_segments::LiveSegment;
use super::outline::{Mark, Outline};
use super::parts::{Change, Lead, Part};
use crate::engine::command_guard as guard;

/// What one command does to the arguments of the shell it runs in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// Takes away this many of the first.
    Shift(usize),
    /// Takes away a number the guard cannot read.
    ShiftUnread,
    /// Gives the shell other arguments.
    Replace,
}

/// A step of a script whose arguments the scan follows as it reads.
#[derive(Clone, Copy)]
pub(super) struct Planned {
    pub(super) step: Step,
    /// False where a branch may skip it. A `shift` in a loop is unsure too.
    pub(super) is_sure: bool,
    /// True where only a `cd` that fails may skip it.
    pub(super) follows_cd: bool,
}

/// What each segment of a script does to the arguments.
pub(super) struct Plan {
    pub(super) steps: Vec<Option<Planned>>,
    /// For each segment, whether a `shift` in a loop around it may have run.
    pub(super) in_shifting_loop: Vec<bool>,
}

impl Plan {
    pub(super) fn new(outline: &Outline) -> Self {
        let Outline {
            segments, marks, ..
        } = outline;
        let steps = steps(outline);
        let mut in_shifting_loop = vec![false; segments.len()];
        let mut planned = Vec::with_capacity(segments.len());
        let mut open = Vec::new();
        for (index, mark) in marks.iter().enumerate() {
            follow(&mark.changes.before, &mut open, &mut ());
            let shifts = |step: &Step| *step != Step::Replace;
            if opens_loop(mark) && steps_in_loop(outline, index, &steps).iter().any(shifts) {
                let first = index + usize::from(lists_words(&segments[index].text));
                in_shifting_loop[first..outline.loop_end(index).max(first)].fill(true);
            }
            planned.push(steps[index].map(|step| {
                let segment = &segments[index];
                let is_apart = segment.piped || segment.backgrounded || mark.changes.negated;
                let goes_on = segment.and_chained || segment.or_chained;
                let may_be_skipped = is_apart
                    || redirect_may_fail(&segment.text)
                    || goes_on && step != Step::Replace
                    || open.last().is_some_and(|open| open.part != Part::Subshell)
                    || !starts_with_step(&segment.text);
                let joins_last = joins_last(outline, index);
                Planned {
                    step,
                    is_sure: !may_be_skipped && !joins_last,
                    follows_cd: !may_be_skipped && follows_only_cds(outline, index),
                }
            }));
            follow(&mark.changes.after, &mut open, &mut ());
        }
        Self {
            steps: planned,
            in_shifting_loop,
        }
    }

    /// True when the script gives its shell other arguments.
    pub(super) fn replaces(&self) -> bool {
        let steps = self.steps.iter().flatten();
        steps.into_iter().any(|step| step.step == Step::Replace)
    }
}

/// A part that is still open.
struct Open<S> {
    part: Part,
    /// What the shell around a subshell keeps.
    outside: Option<S>,
}

/// The arguments each segment of `outline` sees, when its script starts with
/// those of `start`. `None` where the guard does not know them.
///
/// INVARIANT: A step that may be skipped, and any step in a loop, leaves the
/// arguments unsure. So no later reading of them refuses.
pub(super) fn views(outline: &Outline, start: &View) -> Vec<Option<View>> {
    let Outline {
        segments, marks, ..
    } = outline;
    let steps = steps(outline);
    let mut views = Vec::with_capacity(segments.len());
    let mut open = Vec::new();
    let mut now = Some(start.clone());
    let seen = |view: &Option<View>, mark: &Mark| view.clone().filter(|_| !mark.in_function);
    if steps.iter().all(Option::is_none) {
        return marks.iter().map(|mark| seen(&now, mark)).collect();
    }
    for (index, mark) in marks.iter().enumerate() {
        follow(&mark.changes.before, &mut open, &mut now);
        let in_loop = opens_loop(mark).then(|| steps_in_loop(outline, index, &steps));
        let in_loop = in_loop.unwrap_or_default();
        // The list of a `for` is read once, before its first round.
        let reads_once = lists_words(&segments[index].text);
        if !reads_once {
            now = after_rounds(now, &in_loop);
        }
        views.push(seen(&now, mark));
        if reads_once {
            now = after_rounds(now, &in_loop);
        }
        if let Some(step) = steps[index] {
            let segment = &segments[index];
            let may_be_skipped = joins_last(outline, index)
                || is_joined(segment)
                || mark.changes.negated
                || redirect_may_fail(&segment.text);
            let is_sure = !(may_be_skipped || segment.backgrounded)
                && open.last().is_none_or(|open| open.part == Part::Subshell)
                && starts_with_step(&segment.text);
            now = now.and_then(|view| view.after(step, is_sure));
        }
        follow(&mark.changes.after, &mut open, &mut now);
    }
    views
}

fn steps(outline: &Outline) -> Vec<Option<Step>> {
    let all = outline.segments.iter().zip(&outline.marks);
    all.map(|(segment, mark)| step(segment, mark)).collect()
}

fn opens_loop(mark: &Mark) -> bool {
    mark.changes.before.contains(&Change::Opened(Part::Loop))
}

fn is_joined(segment: &LiveSegment) -> bool {
    segment.and_chained || segment.or_chained || segment.piped
}

/// True when the command before segment `index` may skip it, or feeds it.
fn joins_last(outline: &Outline, index: usize) -> bool {
    let opens = |change: &Change| matches!(change, Change::Opened(_));
    index > 0
        && is_joined(&outline.segments[index - 1])
        && !outline.marks[index].changes.before.iter().any(opens)
}

/// True when `&&` joins only `cd` commands in front of segment `index`.
fn follows_only_cds(outline: &Outline, index: usize) -> bool {
    let is_cd = |at: &usize| {
        let segment = &outline.segments[*at];
        let changes = &outline.marks[*at].changes;
        let stands_alone = changes.before.is_empty() && changes.after.is_empty();
        let is_cd = segment.text.split_whitespace().next() == Some("cd");
        segment.and_chained && stands_alone && !changes.negated && is_cd
    };
    let count = (0..index).rev().take_while(is_cd).count();
    count > 0 && !joins_last(outline, index - count)
}

/// The arguments after any number of rounds that each may take `steps`.
fn after_rounds(view: Option<View>, steps: &[Step]) -> Option<View> {
    let mut steps = steps.iter();
    steps.try_fold(view?, |view, step| view.after(*step, false))
}

/// Those of `steps` that the loop which segment `index` opens holds outside any
/// subshell of its own.
fn steps_in_loop(outline: &Outline, index: usize, steps: &[Option<Step>]) -> Vec<Step> {
    let mut open: Vec<Part> = Vec::new();
    let mut follow = |changes: &[Change]| {
        for change in changes {
            match change {
                Change::Opened(part) => open.push(*part),
                Change::Closed(_) => {
                    open.pop();
                }
                Change::NextBranch => {}
            }
        }
        open.contains(&Part::Subshell)
    };
    follow(&outline.marks[index].changes.after);
    let mut held = Vec::from_iter(steps[index]);
    let body = index + 1..outline.loop_end(index);
    for (mark, step) in outline.marks[body.clone()].iter().zip(&steps[body]) {
        let changes = &mark.changes;
        let in_subshell = follow(&changes.before);
        held.extend(step.filter(|_| !in_subshell));
        follow(&changes.after);
    }
    held
}

/// Takes in the parts that `changes` open and close. A subshell gives the
/// arguments back at its end.
fn follow<S: Clone>(changes: &[Change], open: &mut Vec<Open<S>>, now: &mut S) {
    for change in changes {
        match change {
            Change::Opened(part) => open.push(Open {
                part: *part,
                outside: (*part == Part::Subshell).then(|| now.clone()),
            }),
            Change::Closed(_) => {
                if let Some(outside) = open.pop().and_then(|open| open.outside) {
                    *now = outside;
                }
            }
            Change::NextBranch => {}
        }
    }
}

/// True when the loop that `segment` opens goes over a list of words.
fn lists_words(segment: &str) -> bool {
    let mut words = segment.split_whitespace();
    let opener = words.find_map(|word| {
        let word = word.trim_start_matches('(');
        matches!(word, "for" | "select" | "while" | "until").then_some(word)
    });
    matches!(opener, Some("for" | "select"))
}

/// True when the step itself is the first word of `segment`.
fn starts_with_step(segment: &str) -> bool {
    let mut word = segment.trim_start();
    for keyword in ["do", "then", "else"] {
        let rest = word.strip_prefix(keyword);
        word = rest
            .filter(|rest| rest.starts_with([' ', '\t', '\n', '(']))
            .unwrap_or(word);
    }
    let word = word.trim_start_matches(|c: char| c == '(' || c.is_whitespace());
    ["shift", "set"].iter().any(|step| {
        word.strip_prefix(step)
            .is_some_and(|rest| !rest.starts_with(|c: char| !c.is_whitespace() && c != ')'))
    })
}

/// What the command of `segment` does to the arguments.
fn step(segment: &LiveSegment, mark: &Mark) -> Option<Step> {
    let text = segment.text.as_str();
    if mark.in_function || !["shift", "set"].iter().any(|step| text.contains(step)) {
        return None;
    }
    let after_lead = match &mark.changes.lead {
        Lead::Until(at) => &text[*at..],
        _ => text,
    };
    let words = super::floor_argv(after_lead, true);
    let refs: Vec<_> = words.iter().map(|word| word.text.as_str()).collect();
    let heads = guard::head_candidates(&refs, guard::LookupPolicy::KeepLookups);
    let found = heads.iter().find_map(|(head, args)| match head.as_str() {
        "shift" => Some(match args {
            [] => Step::Shift(1),
            [count] => count.parse().map_or(Step::ShiftUnread, Step::Shift),
            _ => Step::ShiftUnread,
        }),
        "set" => first_argument(args).map(|_| Step::Replace),
        _ => None,
    });
    // The text of an `eval` runs in this shell too.
    let evaluates = refs.contains(&"eval");
    let in_text = |step: &str| refs.iter().any(|word| word.contains(step));
    match found {
        None if evaluates && in_text("set -- ") => Some(Step::Replace),
        None if evaluates && in_text("shift") => Some(Step::ShiftUnread),
        found => found,
    }
}

/// Where the options of a `set` with these `words` end, when it may give the
/// shell new arguments. The word there may be a `--`, or a `-` before other
/// words. A `-` alone gives none, and a `+` is read like it. An option that may
/// fail, or that the guard cannot read, ends them too.
pub(super) fn first_argument(words: &[&str]) -> Option<usize> {
    let mut at = 0;
    while let Some(word) = words.get(at) {
        let names = match option(word) {
            None if matches!(*word, "-" | "+") && at + 1 == words.len() => return None,
            None | Some(SetOption::Unsure(_)) => return Some(at),
            Some(SetOption::Array) => return None,
            Some(SetOption::Known(names)) => names,
        };
        let given = words[at + 1..].iter().take(names);
        if !given.clone().all(|name| is_known_name(name)) {
            return Some(at);
        }
        at += 1 + names;
    }
    None
}

/// An option of a `set`. The number says how many `o` it has, each of which takes
/// a word after it as a name.
pub(super) enum SetOption {
    /// `-A`, with which zsh fills a list and keeps the arguments.
    Array,
    /// One that works in bash.
    Known(usize),
    /// One that may fail, or that the guard cannot read.
    Unsure(usize),
}

/// The option that `word` is, if it is one.
pub(super) fn option(word: &str) -> Option<SetOption> {
    let letters = word.strip_prefix(['-', '+'])?;
    let names = letters.matches('o').count();
    if letters.is_empty() || word == "--" {
        None
    } else if letters
        .bytes()
        .all(|b| b"abefhkmnoptuvxBCEHPT".contains(&b))
    {
        Some(SetOption::Known(names))
    } else if letters.contains('A') && letters.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Some(SetOption::Array)
    } else {
        Some(SetOption::Unsure(names))
    }
}

/// True when bash knows `word` as the name after a `-o`. After any other name the
/// `set` may fail and leave the arguments as they are.
pub(super) fn is_known_name(word: &str) -> bool {
    const NAMES: [&str; 27] = [
        "allexport",
        "braceexpand",
        "emacs",
        "errexit",
        "errtrace",
        "functrace",
        "hashall",
        "histexpand",
        "history",
        "ignoreeof",
        "interactive-comments",
        "keyword",
        "monitor",
        "noclobber",
        "noexec",
        "noglob",
        "nolog",
        "notify",
        "nounset",
        "onecmd",
        "physical",
        "pipefail",
        "posix",
        "privileged",
        "verbose",
        "vi",
        "xtrace",
    ];
    NAMES.contains(&word)
}

/// True when `word` may be the name after a `-o`. No shell has one with other
/// characters, so a `set` with a path there fails.
pub(super) fn may_be_name(word: &str) -> bool {
    word.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

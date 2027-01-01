//! What each `shift` and `set` in a script does to the arguments after it.

use super::arguments::View;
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

/// A part that is still open.
struct Open {
    part: Part,
    /// The view the shell around a subshell keeps.
    outside: Option<Option<View>>,
}

/// The arguments each segment of `outline` sees, when its script starts with
/// those of `start`. `None` where the guard does not know them.
///
/// INVARIANT: A step that may be skipped, and any step in a loop, leaves the
/// arguments unsure. So no later reading of them refuses.
pub(super) fn views(outline: &Outline, start: &View) -> Vec<Option<View>> {
    let Outline { segments, marks } = outline;
    let steps: Vec<_> = segments
        .iter()
        .zip(marks)
        .map(|(segment, mark)| step(segment, mark))
        .collect();
    let mut views = Vec::with_capacity(segments.len());
    let mut open: Vec<Open> = Vec::new();
    let mut now = Some(start.clone());
    let seen = |view: &Option<View>, mark: &Mark| view.clone().filter(|_| !mark.in_function);
    if steps.iter().all(Option::is_none) {
        return marks.iter().map(|mark| seen(&now, mark)).collect();
    }
    for (index, mark) in marks.iter().enumerate() {
        let opens_loop = |change: &Change| *change == Change::Opened(Part::Loop);
        let is_loop = mark.changes.before.iter().any(opens_loop);
        follow(&mark.changes.before, &mut open, &mut now);
        let step_in_loop = is_loop.then(|| step_in_loop(outline, index, &steps));
        let step_in_loop = step_in_loop.flatten();
        // The list of a `for` is read once, before its first round.
        let reads_once = lists_words(&segments[index].text);
        if !reads_once {
            now = after_rounds(now, step_in_loop);
        }
        views.push(seen(&now, mark));
        if reads_once {
            now = after_rounds(now, step_in_loop);
        }
        if let Some(step) = steps[index] {
            let segment = &segments[index];
            let opens = |change: &Change| matches!(change, Change::Opened(_));
            let is_joined = |s: &LiveSegment| s.and_chained || s.or_chained || s.piped;
            let joins_last = index > 0
                && is_joined(&segments[index - 1])
                && !mark.changes.before.iter().any(opens);
            let may_be_skipped = joins_last || is_joined(segment) || mark.changes.negated;
            let is_sure = !(may_be_skipped || segment.backgrounded)
                && open.last().is_none_or(|open| open.part == Part::Subshell)
                && starts_with_step(&segment.text);
            now = now.and_then(|view| view.after(step, is_sure));
        }
        follow(&mark.changes.after, &mut open, &mut now);
    }
    views
}

/// The arguments after any number of rounds that each take `step`.
fn after_rounds(view: Option<View>, step: Option<Step>) -> Option<View> {
    match step {
        Some(step) => view.and_then(|view| view.after(step, false)),
        None => view,
    }
}

/// One of `steps` that the loop which segment `index` opens holds outside any
/// subshell of its own. A [`Step::Replace`] comes before the others.
fn step_in_loop(outline: &Outline, index: usize, steps: &[Option<Step>]) -> Option<Step> {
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
    let mut held = steps[index];
    let body = index + 1..outline.loop_end(index);
    for (mark, step) in outline.marks[body.clone()].iter().zip(&steps[body]) {
        let changes = &mark.changes;
        let in_subshell = follow(&changes.before);
        if !in_subshell && (held.is_none() || *step == Some(Step::Replace)) {
            held = *step;
        }
        follow(&changes.after);
    }
    held
}

/// Takes in the parts that `changes` open and close. A subshell gives the
/// arguments back at its end.
fn follow(changes: &[Change], open: &mut Vec<Open>, now: &mut Option<View>) {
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
        "set" => replaces_arguments(args).then_some(Step::Replace),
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

/// True when `set` with these `words` gives the shell new arguments.
fn replaces_arguments(words: &[&str]) -> bool {
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let is_option = word.len() > 1 && word.starts_with(['-', '+']) && *word != "--";
        if !is_option {
            return true;
        }
        if word.contains('A') {
            return false;
        }
        if word.ends_with('o') {
            words.next();
        }
    }
    false
}

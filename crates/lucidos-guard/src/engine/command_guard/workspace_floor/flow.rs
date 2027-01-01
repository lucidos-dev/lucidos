//! Which worlds each command of a script runs in, as `&&`, `||`, branches,
//! loops and an early `exit` decide.

use super::live_segments::LiveSegment;
use super::outline::Outline;
use super::parts::{Change, Lead, Part};
use super::variables::older;
use super::worlds::{Outcomes, Worlds};
use crate::engine::command_guard as guard;
use std::cell::Cell;
use std::rc::Rc;

/// The most branches of a `case` that one decision tells apart.
const MAX_BRANCHES: u32 = 30;

/// Gives each decision a number no other has.
#[derive(Clone, Default)]
pub(super) struct Decisions(Rc<Cell<u32>>);

impl Decisions {
    pub(super) fn next(&self) -> u32 {
        self.0.set(self.0.get() + 1);
        self.0.get()
    }

    /// `worlds` where a new test passed, and where it failed.
    pub(super) fn split(&self, worlds: &Worlds) -> Status {
        Status::of(self.next(), worlds)
    }
}

/// Where a command ran and passed, and where it ran and failed.
#[derive(Clone)]
pub(super) struct Status {
    pub(super) passed: Worlds,
    pub(super) failed: Worlds,
}

impl Status {
    pub(super) fn never() -> Self {
        Self::surely(Worlds::never())
    }

    pub(super) fn surely(passed: Worlds) -> Self {
        Self {
            passed,
            failed: Worlds::never(),
        }
    }

    pub(super) fn of(decision: u32, worlds: &Worlds) -> Self {
        Self {
            passed: worlds.with(Outcomes::passed(decision)),
            failed: worlds.with(Outcomes::failed(decision)),
        }
    }

    pub(super) fn or(self, other: &Self) -> Self {
        Self {
            passed: self.passed.or(&other.passed),
            failed: self.failed.or(&other.failed),
        }
    }

    fn turned(self, turns: bool) -> Self {
        if !turns {
            return self;
        }
        Self {
            passed: self.failed,
            failed: self.passed,
        }
    }
}

/// How a command came out.
pub(super) enum Outcome {
    Ran(Status),
    /// It ends the shell, or the function it stands in.
    Leaves,
    /// It ends the round of the loop this many loops out, or all its rounds.
    LeavesRound {
        loops: usize,
        ends_loop: bool,
    },
}

/// Where one command runs.
#[derive(Clone)]
pub(super) struct Place {
    pub(super) runs: Worlds,
    /// Where the script goes on past the command without it.
    pub(super) skip: Worlds,
}

/// What the text after it says of a part that opens.
#[derive(Clone, Copy, Default)]
struct Shape {
    /// True when a pipe or a `&` runs the part in a child shell.
    in_child: bool,
    /// True when a redirect on the part may fail and skip it.
    redirected: bool,
    /// The branches of a `case`, and whether its last one takes the rest.
    branches: u32,
    takes_rest: bool,
}

/// How a command joins the one before it in its chain.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Joint {
    First,
    And,
    Or,
}

/// One part that is open, or the script itself.
#[derive(Clone)]
struct Frame {
    part: Option<Part>,
    shape: Shape,
    /// Where the next statement of the current branch runs.
    live: Worlds,
    /// Where the script goes on without the current branch.
    skip: Worlds,
    /// The same for the whole part, and where the part itself was reached.
    outer_skip: Worlds,
    reached: Worlds,
    /// `skip` where a round of a loop starts.
    round_skip: Worlds,
    joint: Joint,
    chain: Status,
    completed: bool,
    /// How the last statement came out.
    status: Status,
    /// Where the branches read so far ended, and how.
    ends: Worlds,
    ends_status: Status,
    /// Where the next `else` or `elif` of an `if` runs, or a loop runs no round.
    otherwise: Worlds,
    /// Where a `continue` ended the round.
    continued: Worlds,
    /// The decision of a `case`, and how many branches came.
    decision: u32,
    branch: u32,
    is_until: bool,
    /// True once a round of a `for` was bound, so its `do` starts none.
    is_bound: bool,
    /// True when an `exit`, or a `break` too, left the part early.
    exited: bool,
    left: bool,
    /// True when a `!` turns the status of the next command.
    negated: bool,
    /// True when the guard cannot tell what a `!` turns.
    is_unsure: bool,
}

impl Frame {
    fn new(part: Option<Part>, shape: Shape, live: Worlds, skip: Worlds) -> Self {
        Self {
            part,
            shape,
            reached: live.clone(),
            status: Status::surely(live.clone()),
            live,
            outer_skip: skip.clone(),
            round_skip: skip.clone(),
            skip,
            joint: Joint::First,
            chain: Status::never(),
            completed: false,
            ends: Worlds::never(),
            ends_status: Status::never(),
            otherwise: Worlds::never(),
            continued: Worlds::never(),
            decision: 0,
            branch: 0,
            is_until: false,
            is_bound: false,
            exited: false,
            left: false,
            negated: false,
            is_unsure: false,
        }
    }

    fn place(&self) -> Place {
        let (runs, other) = match self.joint {
            Joint::First => return self.whole(),
            Joint::And => (&self.chain.passed, &self.chain.failed),
            Joint::Or => (&self.chain.failed, &self.chain.passed),
        };
        Place {
            runs: runs.clone(),
            skip: self.skip.clone().or(other),
        }
    }

    fn whole(&self) -> Place {
        Place {
            runs: self.live.clone(),
            skip: self.skip.clone(),
        }
    }

    fn complete(&mut self, status: Status) {
        let status = status.turned(std::mem::take(&mut self.negated));
        let chain = std::mem::replace(&mut self.chain, Status::never());
        self.chain = match self.joint {
            Joint::First => status,
            Joint::And => Status {
                failed: chain.failed.or(&status.failed),
                passed: status.passed,
            },
            Joint::Or => Status {
                passed: chain.passed.or(&status.passed),
                failed: status.failed,
            },
        };
        self.completed = true;
    }

    fn end_statement(&mut self) {
        self.joint = Joint::First;
        if !std::mem::take(&mut self.completed) {
            return;
        }
        self.status = std::mem::replace(&mut self.chain, Status::never());
        if self.left {
            self.live = self.status.passed.clone().or(&self.status.failed);
        }
    }

    fn start_branch(&mut self, live: Worlds, skip: &Worlds) {
        self.skip = self.outer_skip.clone().or(&self.ends).or(skip);
        self.round_skip.clone_from(&self.skip);
        self.status = Status::surely(live.clone());
        self.live = live;
    }

    fn end_branch(&mut self) {
        self.end_statement();
        self.ends.extend(&self.live);
        self.ends.extend(&self.continued);
        self.continued = Worlds::never();
        self.ends_status =
            std::mem::replace(&mut self.ends_status, Status::never()).or(&self.status);
    }
}

/// Follows the segments of one script in the order the shell runs them.
#[derive(Clone)]
pub(super) struct Flow {
    frames: Vec<Frame>,
    decisions: Decisions,
    /// For each segment, the shape of each part it opens.
    shapes: Rc<Vec<Vec<Shape>>>,
    /// True when a branch of a `case` may go on into the next one.
    falls_through: bool,
    /// How many `(` without a command in them are open.
    words_open: usize,
    /// The flow outside the function whose definition is being read.
    outside: Option<Box<Flow>>,
}

impl Flow {
    pub(super) fn new(
        outline: &Outline,
        live: &Worlds,
        decisions: &Decisions,
        falls_through: bool,
    ) -> Self {
        Self {
            frames: vec![Frame::new(
                None,
                Shape::default(),
                live.clone(),
                Worlds::never(),
            )],
            decisions: decisions.clone(),
            shapes: Rc::new(shapes(outline)),
            falls_through,
            words_open: 0,
            outside: None,
        }
    }

    fn top(&mut self) -> &mut Frame {
        let last = self.frames.len() - 1;
        &mut self.frames[last]
    }

    /// Takes in what stands before the command of segment `index`, and says
    /// where that command runs.
    pub(super) fn enter(&mut self, outline: &Outline, index: usize) -> Place {
        let (segment, mark) = (&outline.segments[index], &outline.marks[index]);
        if mark.defines.is_some() || !mark.in_function {
            if let Some(outside) = self.outside.take() {
                *self = *outside;
                let runs = self.top().place().runs;
                self.top().complete(Status::surely(runs));
                self.end_segment(&outline.segments[index - 1]);
            }
        }
        if mark.defines.is_some() {
            self.outside = Some(Box::new(self.clone()));
        }
        let text = segment.text.trim_start();
        match text.split_whitespace().next() {
            Some("then") => {
                let top = self.top();
                top.end_statement();
                let status = std::mem::replace(&mut top.status, Status::never());
                top.otherwise = status.failed.clone();
                top.start_branch(status.passed, &status.failed);
            }
            Some("do") => self.start_round(None),
            _ => {}
        }
        let changes = &mark.changes;
        let is_part =
            |change: &&Change| matches!(change, Change::Opened(part) if *part != Part::Words);
        let opened = changes.before.iter().filter(is_part).count();
        let is_first = changes.negated
            && opened > 0
            && ["then", "do", "else"]
                .iter()
                .fold(text, |text, word| match text.strip_prefix(word) {
                    Some(rest) if rest.starts_with(char::is_whitespace) => rest.trim_start(),
                    _ => text,
                })
                .starts_with('!');
        if is_first {
            self.top().negated ^= true;
        }
        self.follow(&changes.before, outline, index);
        if changes.negated && !is_first {
            self.top().negated ^= true;
        }
        if changes.negated && opened > 1 {
            let first = self.frames.len().saturating_sub(opened);
            self.frames[first..]
                .iter_mut()
                .for_each(|frame| frame.is_unsure = true);
        }
        if opened > 0 {
            let mut words = text.split_whitespace();
            let opener = words.find(|word| ["while", "until", "for", "select"].contains(word));
            let new = self.frames.iter_mut().rev().take(opened);
            for frame in new.filter(|frame| frame.part == Some(Part::Loop)) {
                frame.is_until = opener == Some("until");
            }
        }
        self.top().place()
    }

    /// Takes in how the command of segment `index` came out, if it holds one,
    /// and what stands after it.
    pub(super) fn leave(&mut self, outline: &Outline, index: usize, outcome: Option<Outcome>) {
        let (segment, mark) = (&outline.segments[index], &outline.marks[index]);
        let closes =
            |change: &Change| matches!(change, Change::Closed(part) if *part != Part::Words);
        let after_words = mark.changes.after.iter().fold(self.words_open, words_after);
        if let Some(outcome) = outcome.filter(|_| after_words == 0) {
            let feeds_pipe = segment.piped && !mark.changes.after.iter().any(closes);
            self.take(outcome, feeds_pipe, segment.backgrounded);
        }
        self.follow(&mark.changes.after, outline, index);
        if self.words_open == 0 {
            self.end_segment(segment);
        }
    }

    fn end_segment(&mut self, segment: &LiveSegment) {
        let top = self.top();
        if !top.completed || segment.piped {
            return;
        }
        match (segment.and_chained, segment.or_chained) {
            (true, _) => top.joint = Joint::And,
            (_, true) => top.joint = Joint::Or,
            _ => top.end_statement(),
        }
    }

    fn take(&mut self, outcome: Outcome, feeds_pipe: bool, in_background: bool) {
        let place = self.top().place();
        let is_unsure = self.top().is_unsure;
        let status = match outcome {
            _ if feeds_pipe => return,
            _ if in_background => Status::surely(place.runs),
            Outcome::Ran(_) if is_unsure => self.decisions.split(&place.runs),
            Outcome::Ran(status) => status,
            Outcome::Leaves => {
                for frame in self.frames.iter_mut().rev() {
                    frame.left = true;
                    if frame.is_child() {
                        break;
                    }
                    frame.exited = true;
                }
                Status::never()
            }
            Outcome::LeavesRound { loops, ends_loop } => match self.loop_around(loops) {
                None => self.decisions.split(&place.runs),
                Some(at) => {
                    for frame in &mut self.frames[at..] {
                        frame.left = true;
                        frame.skip.extend(&place.runs);
                    }
                    for frame in &mut self.frames[at + 1..] {
                        frame.outer_skip.extend(&place.runs);
                    }
                    let around = &mut self.frames[at];
                    if ends_loop {
                        around.outer_skip.extend(&place.runs);
                        around.round_skip.extend(&place.runs);
                        around.ends.extend(&place.runs);
                    } else {
                        around.continued.extend(&place.runs);
                    }
                    Status::never()
                }
            },
        };
        self.top().complete(status);
    }

    /// The frame of the loop `loops` loops out, in this shell.
    fn loop_around(&self, loops: usize) -> Option<usize> {
        let mut found = None;
        let mut left = loops.max(1);
        for (at, frame) in self.frames.iter().enumerate().rev() {
            if frame.part == Some(Part::Loop) {
                found = Some(at);
                left -= 1;
            }
            if left == 0 || frame.is_child() {
                break;
            }
        }
        found
    }

    fn follow(&mut self, changes: &[Change], outline: &Outline, index: usize) {
        let closes =
            |change: &Change| matches!(change, Change::Closed(part) if *part != Part::Words);
        let last_close = changes.iter().rposition(closes);
        let segment = &outline.segments[index];
        let mut opened = 0;
        for (at, change) in changes.iter().enumerate() {
            self.words_open = words_after(self.words_open, change);
            match change {
                Change::Opened(Part::Words) | Change::Closed(Part::Words) => {}
                Change::Opened(part) => {
                    let shape = self.shapes[index].get(opened).copied();
                    opened += 1;
                    self.open(*part, shape.unwrap_or_default());
                }
                Change::Closed(_) => self.close(segment.piped && Some(at) == last_close),
                Change::NextBranch => self.next_branch(),
            }
        }
    }

    fn open(&mut self, part: Part, shape: Shape) {
        let place = self.top().place();
        let (mut live, mut skip) = (place.runs.clone(), place.skip);
        let mut constraints = 0;
        for applies in [shape.in_child, shape.redirected] {
            if applies {
                let Status { passed, failed } = self.decisions.split(&live);
                (live, constraints) = (passed, constraints + 1);
                skip.extend(&failed);
            }
        }
        let mut frame = Frame::new(Some(part), shape, live, skip);
        if constraints > 0 {
            frame.reached = place.runs;
        }
        frame.decision = self.decisions.next();
        self.frames.push(frame);
    }

    fn next_branch(&mut self) {
        let falls_through = self.falls_through;
        let decision = self.decisions.next();
        let top = self.top();
        if top.part == Some(Part::If) {
            top.end_branch();
            let live = std::mem::replace(&mut top.otherwise, Worlds::never());
            return top.start_branch(live, &Worlds::never());
        }
        if !matches!(top.part, Some(Part::Patterns | Part::Branch)) {
            return;
        }
        if top.branch == 0 {
            // From here on this holds where the `case` itself was reached.
            top.otherwise = top.live.clone();
        } else {
            top.end_branch();
        }
        let all = top.shape.all_branches();
        let (mine, others) = if falls_through || top.shape.branches > MAX_BRANCHES {
            (Outcomes::passed(decision), Outcomes::failed(decision))
        } else {
            let bit = 1 << top.branch;
            let of = |bits| Outcomes::of(top.decision, bits, all);
            (of(bit), of(all & !bit))
        };
        top.branch += 1;
        let live = top.otherwise.with(mine);
        let others = if all == 1 {
            Worlds::never()
        } else {
            top.otherwise.with(others)
        };
        let live = if all == 1 {
            top.otherwise.clone()
        } else {
            live
        };
        top.start_branch(live, &others);
    }

    /// Starts the next round of a loop. `group` holds where it starts, and
    /// where the shell runs other rounds instead, when that changes here.
    fn start_round(&mut self, group: Option<&(Worlds, Worlds)>) {
        let top = self.top();
        if top.part != Some(Part::Loop) {
            return;
        }
        if let Some((start, others)) = group {
            if top.is_bound {
                top.end_branch();
            } else {
                top.end_statement();
                top.otherwise = top.status.failed.clone();
            }
            top.is_bound = true;
            let skip = top.otherwise.clone().or(others);
            top.start_branch(start.clone(), &skip);
        } else if !top.is_bound {
            top.end_statement();
            let status = std::mem::replace(&mut top.status, Status::never());
            let status = status.turned(top.is_until);
            top.otherwise = status.failed.clone();
            top.start_branch(status.passed, &status.failed);
        }
    }

    /// Starts a round of a `for` that gets a value, and says where it runs.
    pub(super) fn bind_round(&mut self, group: Option<&(Worlds, Worlds)>) -> Place {
        match group {
            Some(_) => self.start_round(group),
            None => self.next_round(),
        }
        self.top().place()
    }

    /// Starts another round of a `for` where the last one ended.
    fn next_round(&mut self) {
        let top = self.top();
        if top.part != Some(Part::Loop) {
            return;
        }
        top.end_statement();
        let continued = std::mem::replace(&mut top.continued, Worlds::never());
        top.live.extend(&continued);
        top.skip.clone_from(&top.round_skip);
        top.status = Status::surely(top.live.clone());
    }

    fn close(&mut self, feeds_pipe: bool) {
        if self.frames.len() < 2 {
            return;
        }
        let Some(mut frame) = self.frames.pop() else {
            return;
        };
        frame.end_branch();
        let is_child = frame.is_child();
        let mut end = frame.ends;
        let mut status = frame.ends_status;
        match frame.part {
            Some(Part::If) => {
                end.extend(&frame.otherwise);
                status.passed.extend(&frame.otherwise);
            }
            Some(Part::Loop) => {
                end.extend(&frame.otherwise);
                if !frame.exited {
                    end.clone_from(&frame.reached);
                }
                status = self.decisions.split(&end);
            }
            Some(Part::Patterns | Part::Branch) => {
                let is_bits = !self.falls_through && frame.shape.branches <= MAX_BRANCHES;
                let missed = match frame.shape.takes_rest {
                    true if is_bits => Worlds::never(),
                    _ if is_bits && frame.branch > 0 => {
                        let (none, all) = (1 << frame.shape.branches, frame.shape.all_branches());
                        let missed = Outcomes::of(frame.decision, none, all);
                        frame.otherwise.with(missed)
                    }
                    _ => frame.reached.clone(),
                };
                end.extend(&missed);
                status.passed.extend(&missed);
            }
            _ => {}
        }
        let redirect_failed = frame.shape.redirected && !frame.shape.in_child;
        if is_child {
            end = frame.reached;
            status = self.decisions.split(&end);
        } else if redirect_failed {
            // Where the redirect failed, the part never ran.
            let missed = &frame.outer_skip;
            let missed = missed.and(&frame.reached);
            end.extend(&missed);
            status.failed.extend(&missed);
        }
        if frame.is_unsure {
            status = self.decisions.split(&end);
        }
        let leaves = frame.exited && !frame.shape.in_child && frame.part != Some(Part::Subshell);
        let leaves_round = frame.left && !frame.exited && frame.part != Some(Part::Loop);
        let outer = self.top();
        outer.left |= leaves || leaves_round;
        if !feeds_pipe {
            outer.complete(status);
        }
    }
}

impl Frame {
    /// True when nothing in it ends the shell around it.
    fn is_child(&self) -> bool {
        self.shape.in_child || self.part == Some(Part::Subshell)
    }
}

impl Shape {
    /// A bit for each branch, and one for no branch at all.
    fn all_branches(self) -> u32 {
        let branches = self.branches.min(MAX_BRANCHES);
        let count = branches + u32::from(!self.takes_rest);
        (1 << count) - 1
    }
}

fn words_after(open: usize, change: &Change) -> usize {
    match change {
        Change::Opened(Part::Words) => open + 1,
        Change::Closed(Part::Words) => open.saturating_sub(1),
        _ => open,
    }
}

/// True when a redirect in `text` may stop its command from running.
pub(super) fn redirect_may_fail(text: &str) -> bool {
    text.contains(['<', '>'])
        && older::redirect_may_fail(&guard::shell_argv(&super::with_unread_as_words(text)))
}

/// The command in segment `index`, after the keywords and patterns before it.
/// `None` when it holds none.
pub(super) fn command_of(outline: &Outline, index: usize) -> Option<&str> {
    const OPENERS: [&str; 11] = [
        "then", "do", "else", "elif", "if", "while", "until", "!", "{", "(", "time",
    ];
    let (text, changes) = (&outline.segments[index].text, &outline.marks[index].changes);
    let mut rest = match &changes.lead {
        Lead::Until(at) | Lead::Function { body: at, .. } => &text[*at..],
        Lead::Nothing if changes.before.contains(&Change::Opened(Part::Patterns)) => return None,
        Lead::Nothing => text.as_str(),
    };
    loop {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let word = &rest[..end];
        if OPENERS.contains(&word) {
            rest = &rest[end..];
        } else if word.starts_with('(') && !word.starts_with("((") {
            rest = &rest[1..];
        } else {
            break;
        }
    }
    let word = rest
        .split(|c: char| c.is_whitespace() || ")<>".contains(c))
        .next();
    let is_closer = matches!(word, Some("fi" | "done" | "esac" | "}"));
    let is_empty = rest.is_empty() || rest.starts_with('#');
    let closed = |change: &Change| matches!(change, Change::Closed(_));
    let ends_a_part = is_closer && changes.before.iter().any(closed);
    (!is_empty && !ends_a_part)
        .then_some(rest)
        .filter(|rest| !matches!(*rest, "done" | "fi" | "esac" | "}"))
}

/// The shape of each part, by the segment that opens it.
fn shapes(outline: &Outline) -> Vec<Vec<Shape>> {
    let mut shapes: Vec<Vec<Shape>> = vec![Vec::new(); outline.segments.len()];
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut is_fed = false;
    for (index, (segment, mark)) in outline.segments.iter().zip(&outline.marks).enumerate() {
        let changes: Vec<_> = mark.changes.all().collect();
        let is_branch = |change: &&Change| **change == Change::NextBranch;
        let mut branches_left = changes.iter().filter(is_branch).count();
        let closes =
            |change: &Change| matches!(change, Change::Closed(part) if *part != Part::Words);
        let last_close = changes.iter().rposition(closes);
        for (at, change) in changes.iter().enumerate() {
            match change {
                Change::Opened(Part::Words) | Change::Closed(Part::Words) => {}
                Change::Opened(_) => {
                    let in_child = is_fed && shapes[index].is_empty();
                    open.push((index, shapes[index].len()));
                    shapes[index].push(Shape {
                        in_child,
                        ..Shape::default()
                    });
                }
                Change::Closed(_) => {
                    let Some((opener, nth)) = open.pop() else {
                        continue;
                    };
                    let shape = &mut shapes[opener][nth];
                    let is_last = Some(at) == last_close;
                    shape.in_child |= is_last && (segment.piped || segment.backgrounded);
                    shape.redirected = redirect_may_fail(&segment.text);
                }
                Change::NextBranch => {
                    branches_left -= 1;
                    let Some((opener, nth)) = open.last().copied() else {
                        continue;
                    };
                    let shape = &mut shapes[opener][nth];
                    if let Lead::Until(end) = mark.changes.lead {
                        shape.branches += 1;
                        let lead = &segment.text[..end];
                        shape.takes_rest |= lead_of(lead, branches_left).is_some_and(takes_rest);
                    }
                }
            }
        }
        if !segment.text.trim().is_empty() {
            is_fed = segment.piped;
        }
    }
    shapes
}

/// `lead` up to the pattern that has `later` patterns of inner `case` commands
/// after it, as `case $X in a)` in `case $X in a) case $Y in *)`.
fn lead_of(lead: &str, later: usize) -> Option<&str> {
    match later {
        0 => Some(lead),
        later => lead
            .rmatch_indices("case ")
            .nth(later - 1)
            .map(|(at, _)| &lead[..at]),
    }
}

/// True when the `case` pattern that ends `lead` is a bare `*`.
fn takes_rest(lead: &str) -> bool {
    let pattern = lead.trim_end().trim_end_matches(')').trim_end();
    pattern.strip_suffix('*').is_some_and(|before| {
        before.is_empty() || before.ends_with(|c: char| c.is_whitespace() || "(|".contains(c))
    })
}

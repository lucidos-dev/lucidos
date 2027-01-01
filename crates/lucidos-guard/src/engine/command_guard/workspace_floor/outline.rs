//! The segments of one script, with the parts each opens and closes and the
//! functions the script defines.

use super::arguments;
use super::live_segments::LiveSegment;
use super::parts::{Change, Changes, Lead, OpenParts};
use super::shifts::Plan;
use std::ops::Range;
use std::rc::Rc;

/// INVARIANT: Marks follow the order of the text, so they hold in each round of
/// a loop that reads a segment again.
pub(super) struct Outline {
    pub(super) segments: Vec<LiveSegment>,
    pub(super) marks: Vec<Mark>,
    /// Set when the scan follows the arguments as it reads, since a `set` in
    /// the script or around it gives them. The segments then stay as typed.
    pub(super) arguments: Option<Plan>,
}

pub(super) struct Mark {
    pub(super) changes: Changes,
    /// How many parts are open where the first command starts.
    pub(super) open_at_command: usize,
    pub(super) open_after: usize,
    /// True when the `|` after it only parts two patterns of a `case`.
    ends_in_pattern: bool,
    /// True in the header and the body of a named function.
    pub(super) in_function: bool,
    /// The function whose header stands here, outside any other function.
    pub(super) defines: Option<Rc<Function>>,
}

/// A function and its body, without the `{` that opens it.
#[derive(PartialEq, Eq)]
pub(super) struct Function {
    pub(super) name: String,
    pub(super) body: Vec<LiveSegment>,
    /// True when the body may name an argument of the call.
    pub(super) names_arguments: bool,
}

impl Outline {
    pub(super) fn new(segments: Vec<LiveSegment>) -> Self {
        let mut outline = Self {
            segments: Vec::with_capacity(segments.len()),
            marks: Vec::with_capacity(segments.len()),
            arguments: None,
        };
        let mut open = OpenParts::default();
        for segment in segments {
            let cuts = open.clone().read(&segment).cuts;
            outline.add(segment, &cuts, &mut open);
        }
        outline.find_functions();
        outline
    }

    /// Adds `segment` as one piece per command. INVARIANT: The output of every
    /// piece goes where that of the whole goes, so each keeps the pipe.
    fn add(&mut self, mut segment: LiveSegment, cuts: &[Range<usize>], open: &mut OpenParts) {
        let whole = std::mem::take(&mut segment.text);
        let mut start = 0;
        for cut in cuts {
            let text = whole[start..cut.start].to_string();
            start = cut.end;
            let ends_branch = !cut.is_empty();
            if whole[start..].trim().is_empty() {
                segment.text = text;
                segment.ends_branch = ends_branch;
                return self.push(segment, open);
            }
            let piece = LiveSegment {
                text,
                piped: segment.piped,
                ends_branch,
                arguments: segment.arguments.clone(),
                ..LiveSegment::default()
            };
            self.push(piece, open);
        }
        segment.text = whole[start..].to_string();
        self.push(segment, open);
    }

    fn push(&mut self, segment: LiveSegment, open: &mut OpenParts) {
        let mut open_at_command = open.count();
        let changes = open.read(&segment);
        for change in &changes.before {
            match change {
                Change::Opened(_) => open_at_command += 1,
                Change::Closed(_) => open_at_command -= 1,
                Change::NextBranch => {}
            }
        }
        let ends_in_pattern = segment.piped && open.in_patterns();
        self.segments.push(segment);
        self.marks.push(Mark {
            ends_in_pattern,
            changes,
            open_at_command,
            open_after: open.count(),
            in_function: false,
            defines: None,
        });
    }

    /// Reads the `|` between two patterns of a `case` as no pipe.
    pub(super) fn without_pattern_pipes(mut self) -> Self {
        for (segment, mark) in self.segments.iter_mut().zip(&self.marks) {
            segment.piped &= !mark.ends_in_pattern;
        }
        self
    }

    fn find_functions(&mut self) {
        let mut index = 0;
        while index < self.marks.len() {
            let Lead::Function { name, body } = &self.marks[index].changes.lead else {
                index += 1;
                continue;
            };
            let (name, (body, end)) = (name.clone(), self.function_body(index, *body));
            for mark in &mut self.marks[index..end] {
                mark.in_function = true;
            }
            let names_arguments = body.iter().any(|s| arguments::are_named_in(&s.text));
            self.marks[index].defines = Some(Rc::new(Function {
                name,
                body,
                names_arguments,
            }));
            index = end;
        }
    }

    /// The body that starts at byte `at` of segment `index`, and the index
    /// after its last segment.
    fn function_body(&self, index: usize, at: usize) -> (Vec<LiveSegment>, usize) {
        let mut body = vec![LiveSegment {
            text: self.segments[index].text[at..].to_string(),
            ..self.segments[index].clone()
        }];
        let mut next = index + 1;
        while next < self.segments.len() && body[body.len() - 1].text.trim().is_empty() {
            body = vec![self.segments[next].clone()];
            next += 1;
        }
        let mut open = OpenParts::default();
        open.read(&body[0]);
        while open.count() > 0 && next < self.segments.len() {
            let segment = &self.segments[next];
            open.read(segment);
            body.push(segment.clone());
            next += 1;
        }
        let in_group = body[0].text.trim_start().strip_prefix('{');
        if let Some(text) = in_group.filter(|text| !text.starts_with(|c: char| !c.is_whitespace()))
        {
            body[0].text = text.to_string();
        }
        (body, next)
    }

    /// The end of the body of the loop segment `header` opens: the index of its
    /// `done`, or the end of the script when none does.
    pub(super) fn loop_end(&self, header: usize) -> usize {
        let loop_depth = self.marks[header].open_after;
        let mut inside = loop_depth;
        for (index, mark) in self.marks.iter().enumerate().skip(header + 1) {
            for change in mark.changes.all() {
                match change {
                    Change::Opened(_) => inside += 1,
                    Change::Closed(_) if inside == loop_depth => return index,
                    Change::Closed(_) => inside -= 1,
                    Change::NextBranch => {}
                }
            }
        }
        self.marks.len()
    }
}

//! The statements of Python code, and the block each one runs in.

use crate::engine::command_guard as guard;

/// The block of the module itself, which is around every other block.
const MODULE: usize = 0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Function,
    Loop,
    /// One branch of the `if` with this number.
    Branch(usize),
    /// A `with`, `try` or `class`, for example.
    Other,
}

struct Block {
    parent: usize,
    kind: Kind,
}

pub(super) struct Statement {
    pub(super) at: usize,
    pub(super) block: usize,
    /// True for the first statement after a colon on one line, as in `if x: y`.
    pub(super) follows_colon: bool,
    pub(super) body: Option<Body>,
}

impl Statement {
    /// A statement of code whose blocks cannot be read.
    pub(super) fn in_module(at: usize) -> Self {
        Self {
            at,
            block: MODULE,
            follows_colon: false,
            body: None,
        }
    }
}

/// The block a statement opens, and the colon in front of it.
#[derive(Clone, Copy)]
pub(super) struct Body {
    pub(super) block: usize,
    pub(super) colon: usize,
}

/// Whether two blocks are branches of one `if`, so one run enters only one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Exclusive {
    No,
    Always,
    /// Another round of a loop may enter the other branch.
    InOneRound,
}

pub(super) struct Blocks {
    blocks: Vec<Block>,
    /// In code order.
    pub(super) statements: Vec<Statement>,
    /// Each `break` and `continue`, in code order, with its block.
    exits: Vec<(usize, usize)>,
}

/// A block that later lines may still add to.
struct Open {
    block: usize,
    indent: usize,
    /// The `if` that an `elif` or `else` at this level continues.
    chain: Option<usize>,
}

impl Blocks {
    /// `None` when a string never ends, so no statement can be placed.
    pub(super) fn read(code: &str) -> Option<Self> {
        let mut found = Self {
            blocks: vec![Block {
                parent: MODULE,
                kind: Kind::Other,
            }],
            statements: Vec::new(),
            exits: Vec::new(),
        };
        let mut open: Vec<Open> = Vec::new();
        let mut opened = None;
        let mut at = 0;
        while at < code.len() {
            let (indent, start) = indent_of(code, at);
            if code[start..].starts_with(['\n', '\r', '#']) || start == code.len() {
                at = next_line(code, start);
                continue;
            }
            while open.len() > 1 && open.last().is_some_and(|top| indent < top.indent) {
                open.pop();
            }
            let deeper = open.last().is_none_or(|top| indent > top.indent);
            if deeper {
                let parent = open.last().map(|top| top.block);
                let block = match (parent, opened) {
                    (None, _) => MODULE,
                    (_, Some(body)) => body,
                    (Some(parent), None) => found.add(parent, Kind::Other),
                };
                open.push(Open {
                    block,
                    indent,
                    chain: None,
                });
            }
            (opened, at) = found.read_line(code, start, open.last_mut()?)?;
        }
        Some(found)
    }

    fn add(&mut self, parent: usize, kind: Kind) -> usize {
        self.blocks.push(Block { parent, kind });
        self.blocks.len() - 1
    }

    /// Reads one line with its continuations. Returns the block that the lines
    /// below it fill, and where the next line starts.
    fn read_line(
        &mut self,
        code: &str,
        start: usize,
        level: &mut Open,
    ) -> Option<(Option<usize>, usize)> {
        let mut at = start;
        let mut block = level.block;
        let mut is_first = true;
        let mut follows_colon = false;
        loop {
            at = skip_blanks(code, at);
            if code[at..].starts_with(['\n', '\r', '#']) || at == code.len() {
                return Some((None, next_line(code, at)));
            }
            let mut word = word_at(code, at);
            if word == "async" {
                at = skip_blanks(code, at + word.len());
                word = word_at(code, at);
            }
            let kind = if is_first {
                self.kind_of(word, level)
            } else {
                None
            };
            is_first = false;
            let colon = match kind {
                Some(_) => find_end(code, at, ':')?,
                None => at,
            };
            let body = kind
                .filter(|_| code[colon..].starts_with(':'))
                .map(|kind| Body {
                    block: self.add(block, kind),
                    colon,
                });
            self.statements.push(Statement {
                at,
                block,
                follows_colon,
                body,
            });
            follows_colon = body.is_some();
            if let Some(Body { block: body, .. }) = body {
                at = skip_blanks(code, colon + 1);
                if code[at..].starts_with(['\n', '\r', '#']) || at == code.len() {
                    return Some((Some(body), next_line(code, at)));
                }
                block = body;
                continue;
            }
            if matches!(word, "break" | "continue") {
                self.exits.push((at, block));
            }
            at = find_end(code, at, ';')?;
            if !code[at..].starts_with(';') {
                return Some((None, next_line(code, at)));
            }
            at += 1;
        }
    }

    /// What block `word` opens at the start of a line, and which `if` goes on.
    fn kind_of(&self, word: &str, level: &mut Open) -> Option<Kind> {
        let chain = level.chain.take();
        let kind = match word {
            // The next block to be added is this branch, so its number is free.
            "if" => Kind::Branch(self.blocks.len()),
            "elif" | "else" => chain.map_or(Kind::Other, Kind::Branch),
            "for" | "while" => Kind::Loop,
            "def" => Kind::Function,
            "with" | "try" | "except" | "finally" | "class" => Kind::Other,
            _ => return None,
        };
        if let Kind::Branch(chain) = kind {
            level.chain = Some(chain);
        }
        Some(kind)
    }

    /// The block of the statement that `at` is in.
    pub(super) fn block_at(&self, at: usize) -> usize {
        let next = self.statements.partition_point(|found| found.at <= at);
        next.checked_sub(1)
            .map_or(MODULE, |index| self.statements[index].block)
    }

    /// `block` and each block around it, out to the module.
    fn outward(&self, block: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(Some(block), |&block| {
            (block != MODULE).then(|| self.blocks[block].parent)
        })
    }

    /// True when `outer` is `inner` or a block around it.
    pub(super) fn is_around(&self, outer: usize, inner: usize) -> bool {
        self.outward(inner).any(|block| block == outer)
    }

    fn function_of(&self, block: usize) -> usize {
        self.outward(block)
            .find(|&block| self.blocks[block].kind == Kind::Function)
            .unwrap_or(MODULE)
    }

    /// True when code in `reader` can see a name that `block` assigns.
    pub(super) fn is_in_scope(&self, block: usize, reader: usize) -> bool {
        self.is_around(self.function_of(block), reader)
    }

    /// The loop that a `break` in `block` leaves.
    fn loop_of(&self, block: usize) -> Option<usize> {
        self.outward(block)
            .take_while(|&block| self.blocks[block].kind != Kind::Function)
            .find(|&block| self.blocks[block].kind == Kind::Loop)
    }

    pub(super) fn exclusive(&self, a: usize, b: usize) -> Exclusive {
        let around_a: Vec<usize> = self.outward(a).collect();
        let around_b: Vec<usize> = self.outward(b).collect();
        let shared = around_a
            .iter()
            .rev()
            .zip(around_b.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let below = |around: &[usize]| {
            let index = around.len().checked_sub(shared + 1)?;
            Some(self.blocks[around[index]].kind)
        };
        match (below(&around_a), below(&around_b)) {
            (Some(Kind::Branch(a)), Some(Kind::Branch(b))) if a == b => {
                match self.loop_of(around_a[around_a.len() - shared]) {
                    Some(_) => Exclusive::InOneRound,
                    None => Exclusive::Always,
                }
            }
            _ => Exclusive::No,
        }
    }

    /// True when a `break` or `continue` after `from` may skip the statement
    /// at `to`. `block_from` and `block_to` are the blocks of the two.
    pub(super) fn may_skip(
        &self,
        (from, block_from): (usize, usize),
        (to, block_to): (usize, usize),
        spend: impl Fn(usize) -> bool,
    ) -> bool {
        let first = self.exits.partition_point(|(at, _)| *at < from);
        self.exits[first..]
            .iter()
            .take_while(|(at, _)| *at < to)
            .any(|&(_, exit)| {
                !spend(1)
                    || self.exclusive(block_from, exit) == Exclusive::No
                        && self
                            .loop_of(exit)
                            .is_some_and(|left| self.is_around(left, block_to))
            })
    }
}

/// The width of the blanks at `at`, as Python counts them, and their end.
fn indent_of(code: &str, at: usize) -> (usize, usize) {
    let mut width = 0;
    let mut end = at;
    for byte in code[at..].bytes() {
        match byte {
            b' ' => width += 1,
            b'\t' => width = (width / 8 + 1) * 8,
            b'\x0c' => width = 0,
            _ => break,
        }
        end += 1;
    }
    (width, end)
}

fn skip_blanks(code: &str, at: usize) -> usize {
    code.len() - code[at..].trim_start_matches([' ', '\t']).len()
}

fn next_line(code: &str, at: usize) -> usize {
    code[at..].find('\n').map_or(code.len(), |end| at + end + 1)
}

fn word_at(code: &str, at: usize) -> &str {
    if code[at..].starts_with(|c: char| c == '_' || c.is_alphanumeric()) {
        &code[at..guard::python_word_end(code, at)]
    } else {
        ""
    }
}

/// The first `wanted` outside brackets and strings, or where the line ends.
/// `None` when a string never ends.
fn find_end(code: &str, at: usize, wanted: char) -> Option<usize> {
    let mut i = at;
    let mut open = 0usize;
    while let Some(c) = code[i..].chars().next() {
        match c {
            '#' => {
                i += code[i..].find('\n').unwrap_or(code.len() - i);
                continue;
            }
            '\n' if open == 0 => return Some(i),
            '\\' => {
                i += 1;
                i += code[i..].chars().next().map_or(0, char::len_utf8);
                i += usize::from(code[..i].ends_with('\r') && code[i..].starts_with('\n'));
                continue;
            }
            '\'' | '"' => {
                i = guard::python_string_end(code, i, "")?;
                continue;
            }
            _ if c == '_' || c.is_alphanumeric() => {
                let end = guard::python_word_end(code, i);
                let word = &code[i..end];
                let is_prefix =
                    code[end..].starts_with(['\'', '"']) && guard::is_python_string_prefix(word);
                i = if is_prefix {
                    guard::python_string_end(code, end, word)?
                } else {
                    end
                };
                continue;
            }
            '(' | '[' | '{' => open += 1,
            ')' | ']' | '}' => open = open.saturating_sub(1),
            _ if c == wanted && open == 0 && !code[i..].starts_with(":=") => return Some(i),
            _ => {}
        }
        i += c.len_utf8();
    }
    Some(code.len())
}

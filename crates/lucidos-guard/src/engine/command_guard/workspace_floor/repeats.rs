//! Which tests of a script surely come out as an earlier test of the same text.
//!
//! INVARIANT: The lists here are closed. A form or a name they do not hold ends
//! the pairing, so the two tests count as two decisions.

use super::live_segments::LiveSegment;
use super::outline::{Mark, Outline};
use super::parts::{Change, Part};
use crate::engine::command_guard as guard;
use std::collections::BTreeMap;
use std::ops::Range;

/// The builtins, reserved words and hooks of the bash and the zsh manual, with
/// the zsh modules. Those of `zsh/files` do what the programs of that name do,
/// and set no variable, so they are left out.
const SHELL_WORDS: &str = "\
    - . : [ [[ ]] ! { } alias always autoload bg bind bindkey break builtin bye caller cap case \
    catch cd chdir chpwd clone command command_not_found_handle command_not_found_handler \
    comparguments compcall compctl compdescribe compfiles compgen compgroups complete compopt \
    compquote compset comptags comptry compvalues continue coproc declare dirs disable disown do \
    done echo echotc echoti elif else emulate enable end esac eval example exec exit export false \
    fc fg fi float for foreach function functions getcap getln getopts hash help history if in \
    integer jobs kill let limit local log logout mapfile nocorrect noglob patch_zsh pcre_compile \
    pcre_match pcre_study periodic popd precmd preexec print printf private pushd pushln pwd r \
    read readarray readonly rehash repeat return sched select set setcap setopt shift shopt \
    source stat strftime suspend syserror sysopen sysread sysseek syswrite test then throw time \
    times trap true ttyctl type typeset ulimit umask unalias unfunction unhash unlimit unset \
    unsetopt until vared wait whence where which while zcompile zcurses zdelattr zf_chgrp \
    zf_chmod zf_chown zf_ln zf_mkdir zf_mv zf_rm zf_rmdir zf_sync zformat zftp zgdbmpath zgetattr \
    zle zlistattr zmodload zparseopts zprof zpty zregexparse zselect zsetattr \
    zsh_directory_name zshaddhistory zshexit zsocket zstat zstyle zsystem ztcp ztie zuntie";

/// The variables the two manuals list.
const SHELL_VARIABLES: &str = "\
    _ ARGC ARGV0 BAUD BUFFER BUFFERLINES CDPATH CHILD_MAX COLUMNS COMPREPLY CONTEXT COPROC \
    CORRECT_IGNORE CORRECT_IGNORE_FILE CPUTYPE CURRENT CURSOR CUTBUFFER DIRSTACK DIRSTACKSIZE \
    EDITOR EGID EMACS ENV EPOCHREALTIME EPOCHSECONDS ERRNO EUID EXECIGNORE FCEDIT FIGNORE FPATH \
    FUNCNAME FUNCNEST GID GLOBIGNORE GLOBSORT GROUPS HELPDIR HOME HOST HOSTFILE HOSTNAME HOSTTYPE \
    IFS IGNOREEOF INPUTRC INSIDE_EMACS IPREFIX ISUFFIX KEYBOARD_HACK KEYMAP KEYS \
    KEYS_QUEUED_COUNT KEYTIMEOUT LANG LASTABORTEDSEARCH LASTSEARCH LASTWIDGET LBUFFER LINENO \
    LINES LISTMAX LOGCHECK LOGNAME MACHTYPE MAIL MAILCHECK MAILPATH MANPATH MAPFILE MARK MATCH \
    MBEGIN MEND MENUSELECT MODULE_PATH NULLCMD NUMERIC OLDPWD OPTARG OPTERR OPTIND OSTYPE PATH \
    PENDING PERIOD PIPESTATUS POSIXLY_CORRECT POSTDISPLAY POSTEDIT PPID PREBUFFER PREDISPLAY \
    PREFIX PSVAR PWD QIPREFIX QISUFFIX RANDOM RBUFFER READNULLCMD REGION_ACTIVE REPLY \
    REPORTMEMORY REPORTTIME SAVEHIST SECONDS SHELL SHELLOPTS SHLVL SPROMPT SRANDOM STTY SUFFIX \
    TERM TERMINFO TERMINFO_DIRS TIMEFMT TIMEFORMAT TMOUT TMPDIR TMPPREFIX TMPSUFFIX \
    TRY_BLOCK_ERROR TRY_BLOCK_INTERRUPT TTY TTYIDLE UID UNDO_CHANGE_NO UNDO_LIMIT_NO USERNAME \
    VENDOR VISUAL WATCH WATCHFMT WIDGET WIDGETFUNC WIDGETSTYLE WORDCHARS ZBEEP ZDOTDIR aliases \
    argv auto_resume builtins cdpath chpwd_functions commands comppostfuncs compprefuncs \
    compstate context dirstack epochtime errnos expl fignore fpath funcfiletrace funcsourcetrace \
    funcstack functions functions_source functrace galiases histchars history historywords incarg \
    jobdirs jobstates jobtexts keymaps killring langinfo line mailpath manpath mapfile match \
    mbegin mend module_path modules nameddirs opt_args options parameters patchars path \
    periodic_functions pipestatus precmd_functions preexec_functions prompt psvar \
    region_highlight registers reply reswords saliases signals status sysparams termcap terminfo \
    userdirs usergroups watch widgets words";
/// What starts the names of whole groups of those variables.
const SHELL_VARIABLE_GROUPS: [&str; 24] = [
    "BASH",
    "COMP_",
    "HIST",
    "ISEARCHMATCH",
    "LC_",
    "PROMPT",
    "PS",
    "READLINE_",
    "RPROMPT",
    "RPS",
    "SUFFIX_",
    "TCP_",
    "YANK_",
    "ZCURSES_",
    "ZFTP_",
    "ZLE_",
    "ZLS_",
    "ZSH",
    "dis_",
    "tcp_",
    "zcurses_",
    "zle_",
    "zsh",
    "OPT",
];

fn is_listed_word(name: &str) -> bool {
    name.starts_with("TRAP") || SHELL_WORDS.split_whitespace().any(|word| word == name)
}

/// True for a name an assignment may set without any other effect.
fn is_plain_name(name: &str) -> bool {
    guard::is_env_var_name(name)
        && !SHELL_VARIABLE_GROUPS
            .iter()
            .any(|group| name.starts_with(group))
        && !SHELL_VARIABLES.split_whitespace().any(|word| word == name)
}

/// For each segment, the earlier one that holds the same test. Empty when none
/// does.
pub(super) type Leaders = Vec<Option<usize>>;

/// The repeated tests of a script that no other script started.
#[derive(Default)]
pub(super) struct Repeats {
    pub(super) script: Leaders,
    /// The same for the body of the one function it defines.
    pub(super) function: Option<(String, Leaders)>,
}

/// The repeated tests in `outline`, whose text no argument was filled into.
pub(super) fn find(outline: &Outline) -> Repeats {
    let (segments, marks) = (&outline.segments, &outline.marks);
    let mut defined = marks.iter().filter_map(|mark| mark.defines.as_ref());
    let Some(function) = defined.next() else {
        let script = Walk::new(false, None).leaders(segments, marks);
        return Repeats {
            script,
            function: None,
        };
    };
    let name = function.name.as_str();
    let is_free = guard::is_env_var_name(name) && !is_listed_word(name);
    if defined.next().is_some() || !is_free {
        return Repeats::default();
    }
    // The call reads the body, so all the shell ran before the call counts.
    let calls = |segment: &LiveSegment| read(&segment.text).is_some_and(|line| line.names(name));
    let last_call = segments
        .iter()
        .zip(marks)
        .rposition(|(segment, mark)| !mark.in_function && calls(segment));
    let mut outside = Walk::new(false, Some(name));
    let is_listed = (0..last_call.map_or(0, |at| at + 1))
        .filter(|at| !marks[*at].in_function)
        .all(|at| outside.takes(at, segments, marks));
    if !is_listed {
        return Repeats::default();
    }
    let body = Outline::new(function.body.clone());
    if body.segments.len() != function.body.len() {
        return Repeats::default();
    }
    let leaders = Walk::new(true, None)
        .without(name)
        .leaders(&body.segments, &body.marks);
    Repeats {
        script: Vec::new(),
        function: Some((name.to_string(), leaders)),
    }
}

/// Reads the commands of one script or body, in order.
struct Walk<'n> {
    in_function: bool,
    /// The function a command may call here.
    callable: Option<&'n str>,
    /// The function that is read here, which no command may call.
    banned: Option<&'n str>,
    /// The first segment of each test that still counts, by its text and shell.
    tests: BTreeMap<(String, usize), Test>,
    /// The subshells that are open, each with a number.
    shells: Vec<usize>,
    parts: Vec<bool>,
    count: usize,
}

struct Test {
    segment: usize,
    names: Vec<String>,
}

impl<'n> Walk<'n> {
    fn new(in_function: bool, callable: Option<&'n str>) -> Self {
        Self {
            in_function,
            callable,
            banned: None,
            tests: BTreeMap::new(),
            shells: vec![0],
            parts: Vec::new(),
            count: 0,
        }
    }

    fn without(mut self, name: &'n str) -> Self {
        self.banned = Some(name);
        self
    }

    fn leaders(mut self, segments: &[LiveSegment], marks: &[Mark]) -> Leaders {
        let mut leaders = Vec::new();
        for at in 0..segments.len() {
            let shell = self.shell_of(&marks[at].changes.before);
            if !self.takes(at, segments, marks) {
                break;
            }
            let Some(line) = read(&segments[at].text) else {
                break;
            };
            let is_piped = segments[at].piped || at > 0 && segments[at - 1].piped;
            let Some(names) = line.test_names().filter(|_| !is_piped) else {
                continue;
            };
            let key = (line.command_text(&segments[at].text), shell);
            let test = self.tests.entry(key).or_insert(Test { segment: at, names });
            if test.segment != at {
                leaders.resize(segments.len(), None);
                leaders[at] = Some(test.segment);
            }
        }
        leaders
    }

    /// The shell that runs a command after `changes`, which are not taken in.
    fn shell_of(&self, changes: &[Change]) -> usize {
        let opened = changes.contains(&Change::Opened(Part::Subshell));
        if opened {
            self.count + 1
        } else {
            self.shells[self.shells.len() - 1]
        }
    }

    /// True when the list holds the command of segment `at`. Drops each test
    /// that the command may change.
    fn takes(&mut self, at: usize, segments: &[LiveSegment], marks: &[Mark]) -> bool {
        let (segment, changes) = (&segments[at], &marks[at].changes);
        for change in changes.all() {
            match change {
                Change::Opened(Part::If | Part::Group) => self.parts.push(false),
                Change::Opened(Part::Subshell) => {
                    self.count += 1;
                    self.shells.push(self.count);
                    self.parts.push(true);
                }
                Change::Opened(_) => return false,
                Change::Closed(_) => {
                    if self.parts.pop() == Some(true) {
                        self.shells.pop();
                    }
                }
                Change::NextBranch => {}
            }
        }
        if segment.backgrounded || segment.ends_branch || !segment.inputs.is_empty() {
            return false;
        }
        let Some(line) = read(&segment.text) else {
            return false;
        };
        let Some(kind) = line.kind(self.in_function, self.callable, self.banned) else {
            return false;
        };
        match kind {
            Kind::Sets(name) => self.tests.retain(|_, test| !test.names.contains(&name)),
            Kind::Moves => self
                .tests
                .retain(|_, test| !test.names.iter().any(|n| n == "PWD")),
            Kind::Plain => {}
        }
        true
    }
}

/// What a listed command does to a later test.
enum Kind {
    Plain,
    Sets(String),
    Moves,
}

#[derive(Default)]
struct Word {
    range: Range<usize>,
    /// The text without quotes. Each part the shell fills in is left out.
    text: String,
    /// The names it refers to, and whether quotes cover each.
    names: Vec<(String, bool)>,
    has_output: bool,
    is_quoted: bool,
    /// True when an unquoted `*`, `?` or `~` is in it.
    is_pattern: bool,
    /// True when an unquoted bracket, brace or `!` is in it.
    has_bracket: bool,
    /// True when it starts with an unquoted `NAME=`.
    sets: bool,
}

impl Word {
    fn is(&self, text: &str) -> bool {
        self.is_written_out() && !self.is_quoted && self.text == text
    }

    fn is_written_out(&self) -> bool {
        self.names.is_empty() && !self.has_output && !self.is_pattern
    }
}

/// The words of one segment, in the forms the list allows.
struct Line {
    words: Vec<Word>,
    redirected: bool,
}

impl Line {
    fn command_text(&self, segment: &str) -> String {
        let (first, last) = (self.words.first(), self.words.last());
        let range = first.map_or(0, |w| w.range.start)..last.map_or(0, |w| w.range.end);
        segment[range].to_string()
    }

    fn names(&self, command: &str) -> bool {
        self.words.first().is_some_and(|word| word.is(command))
    }

    fn kind(
        &self,
        in_function: bool,
        callable: Option<&str>,
        banned: Option<&str>,
    ) -> Option<Kind> {
        let Some((head, args)) = self.words.split_first() else {
            return (!self.redirected).then_some(Kind::Plain);
        };
        if banned.is_some_and(|name| head.is(name)) {
            return None;
        }
        if head.sets {
            return self.assignment(head, args);
        }
        if !head.is_written_out() || head.is_quoted {
            return None;
        }
        let is_plain = !self.redirected;
        let plain = |holds: bool| holds.then_some(Kind::Plain);
        match head.text.as_str() {
            "[" | "[[" | "test" => plain(is_plain && self.operands().is_some()),
            "export" => self.declared(args),
            "local" if in_function => self.declared(args),
            "echo" | "true" | "false" | ":" | "pwd" => Some(Kind::Plain),
            "exit" | "return" => {
                let is_number = |word: &Word| {
                    word.is_written_out() && word.text.chars().all(|c| c.is_ascii_digit())
                };
                plain(is_plain && args.len() < 2 && args.iter().all(is_number))
            }
            "set" => plain(is_plain && sets_only_safe_options(args)),
            "cd" => is_plain.then_some(Kind::Moves),
            name if callable == Some(name) => plain(is_plain),
            name => {
                let is_program = |c: char| c.is_ascii_alphanumeric() || "_-./+".contains(c);
                plain(name.chars().all(is_program) && !is_listed_word(name))
            }
        }
    }

    fn declared(&self, args: &[Word]) -> Option<Kind> {
        let (word, rest) = args.split_first()?;
        self.assignment(word, rest)
    }

    fn assignment(&self, word: &Word, rest: &[Word]) -> Option<Kind> {
        let (name, _) = word.text.split_once('=')?;
        let is_plain = word.sets && rest.is_empty() && !self.redirected && is_plain_name(name);
        is_plain.then(|| Kind::Sets(name.to_string()))
    }

    /// The words a test compares, in the forms the list allows.
    fn operands(&self) -> Option<Vec<&Word>> {
        let (head, args) = self.words.split_first()?;
        let closer = match head.text.as_str() {
            "[" => "]",
            "[[" => "]]",
            _ => "",
        };
        let args = match args.split_last() {
            _ if closer.is_empty() => args,
            Some((last, args)) if last.is(closer) => args,
            _ => return None,
        };
        let is_option = |word: &Word| word.is_written_out() && word.text.starts_with('-');
        let operands = match args {
            [word] if !is_option(word) && !word.is("!") => vec![word],
            [option, word] if option.is("-n") || option.is("-z") => vec![word],
            [word, operator, other] if operator.is("=") || operator.is("!=") => vec![word, other],
            _ => return None,
        };
        let is_safe = |word: &&Word| {
            closer == "]]" || !word.is_pattern && word.names.iter().all(|(_, quoted)| *quoted)
        };
        operands.iter().all(is_safe).then_some(operands)
    }

    /// The names a test reads, when each run of it reads the same values.
    fn test_names(&self) -> Option<Vec<String>> {
        let head = self.words.first()?;
        if !(head.is("[") || head.is("[[") || head.is("test")) || self.redirected {
            return None;
        }
        let operands = self.operands()?;
        if operands.iter().any(|word| word.has_output) {
            return None;
        }
        let names = operands.iter().flat_map(|word| &word.names);
        let names: Vec<String> = names.map(|(name, _)| name.clone()).collect();
        let is_steady = |name: &String| {
            name == "PWD" || name.starts_with(|c: char| c.is_ascii_digit()) || is_plain_name(name)
        };
        names.iter().all(is_steady).then_some(names)
    }
}

/// True for `-e`, `-u` and `-o pipefail`, also joined as in `-euo pipefail`.
fn sets_only_safe_options(args: &[Word]) -> bool {
    let mut args = args.iter();
    let mut any = false;
    while let Some(word) = args.next() {
        let options = word
            .text
            .strip_prefix('-')
            .filter(|_| word.is_written_out());
        let Some(options) = options.filter(|options| !options.is_empty()) else {
            return false;
        };
        let (flags, takes_name) = match options.strip_suffix('o') {
            Some(flags) => (flags, true),
            None => (options, false),
        };
        let is_safe = flags.chars().all(|c| matches!(c, 'e' | 'u'));
        if !is_safe || takes_name && !args.next().is_some_and(|name| name.is("pipefail")) {
            return false;
        }
        any = true;
    }
    any
}

/// The command in `segment`, without the keywords and brackets around it.
/// `None` when it holds a form that the list does not name.
fn read(segment: &str) -> Option<Line> {
    let mut line = tokens(segment)?;
    let leads = line.words.iter().take_while(|word| opens(word)).count();
    line.words.drain(..leads);
    if line
        .words
        .first()
        .is_some_and(|word| word.is("fi") || word.is("}"))
    {
        line.words.remove(0);
        // A redirect on a group may fail and skip all of it.
        return (line.words.is_empty() && !line.redirected).then_some(line);
    }
    Some(line)
}

/// True for a word that may stand before a command.
fn opens(word: &Word) -> bool {
    let openers = ["if", "then", "elif", "else", "{", "!"];
    openers.iter().any(|opener| word.is(opener))
}

fn tokens(segment: &str) -> Option<Line> {
    let spans = guard::substitution_spans(segment);
    let mut line = Line {
        words: Vec::new(),
        redirected: false,
    };
    let mut word: Option<Word> = None;
    let mut in_quotes = false;
    let mut takes_target = false;
    let mut has_closed = false;
    let mut at = 0;
    while let Some(c) = segment[at..].chars().next() {
        let start = at;
        at += c.len_utf8();
        let rest = &segment[at..];
        if !in_quotes && (c.is_whitespace() || "()<>".contains(c)) {
            let glued = word.take();
            match (c, glued) {
                ('<' | '>', glued) => {
                    let descriptor = glued.as_ref().map(|word| word.text.as_str());
                    let is_digit =
                        |text: &str| text.len() == 1 && text.as_bytes()[0].is_ascii_digit();
                    if takes_target || has_closed || !descriptor.is_none_or(is_digit) {
                        return None;
                    }
                    line.redirected = true;
                    if descriptor == Some("2") && c == '>' && rest.starts_with("&1") {
                        at += 2;
                        let next = segment[at..].chars().next();
                        if next.is_some_and(|c| !c.is_whitespace() && c != ')') {
                            return None;
                        }
                        continue;
                    }
                    if c == '>' && rest.starts_with('>') {
                        at += 1;
                    }
                    if segment[at..].starts_with(['<', '>', '&', '|', '!', '(']) {
                        return None;
                    }
                    takes_target = true;
                }
                (_, glued) => {
                    if let Some(done) = glued {
                        if takes_target {
                            takes_target = false;
                        } else {
                            line.words.push(done);
                        }
                    }
                    match c {
                        '(' => {
                            let starts = line.words.iter().all(opens) && !line.redirected;
                            if !starts || rest.starts_with('(') {
                                return None;
                            }
                        }
                        ')' => has_closed = true,
                        _ => {}
                    }
                }
            }
            continue;
        }
        // Only another `)` or nothing may follow the one that ends a subshell.
        if has_closed {
            return None;
        }
        let word = word.get_or_insert_with(|| Word {
            range: start..start,
            ..Word::default()
        });
        if let Some(span) = spans.iter().find(|span| span.whole.start == start) {
            if !span.splices || rest.starts_with("((") {
                return None;
            }
            word.has_output = true;
            at = span.whole.end;
            word.range.end = at;
            continue;
        }
        match c {
            '"' => {
                in_quotes = !in_quotes;
                word.is_quoted = true;
            }
            '\'' if !in_quotes => {
                let end = rest.find('\'')?;
                word.text.push_str(&rest[..end]);
                word.is_quoted = true;
                at += end + 1;
            }
            '$' => {
                let (name, len) = reference(rest)?;
                at += len;
                if segment[at..].starts_with('[') {
                    return None;
                }
                word.names.push((name.to_string(), in_quotes));
            }
            '\\' if in_quotes => at += rest.chars().next()?.len_utf8(),
            '`' => return None,
            _ if in_quotes => word.text.push(c),
            '*' | '?' | '~' => word.is_pattern = true,
            '[' | ']' | '{' | '}' | '!' => {
                word.has_bracket = true;
                word.text.push(c);
            }
            '=' => {
                let is_first = !word.text.contains('=') && !word.text.is_empty();
                word.sets |= is_first && word.is_written_out() && !word.is_quoted;
                word.text.push(c);
            }
            _ if c.is_alphanumeric() || "_-./,:%+@".contains(c) => word.text.push(c),
            _ => return None,
        }
        word.range.end = at;
    }
    if in_quotes {
        return None;
    }
    match word {
        Some(done) if !takes_target => line.words.push(done),
        None if takes_target => return None,
        _ => {}
    }
    line.words
        .iter()
        .all(has_only_whole_brackets)
        .then_some(line)
}

/// True when each bracket, brace, `!` and leading `=` in `word` is quoted or
/// makes a word of its own.
fn has_only_whole_brackets(word: &Word) -> bool {
    const WHOLE: [&str; 9] = ["[", "[[", "]", "]]", "{", "}", "!", "!=", "="];
    let is_whole = !word.is_quoted && word.names.is_empty() && WHOLE.contains(&&*word.text);
    is_whole || !word.has_bracket && (word.is_quoted || !word.text.starts_with('='))
}

/// The name that the text after a `$` refers to, and how long that text is.
fn reference(rest: &str) -> Option<(&str, usize)> {
    let (inner, braces) = match rest.strip_prefix('{') {
        Some(inner) => (inner, 2),
        None => (rest, 0),
    };
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut end = inner.find(|c| !is_name(c)).unwrap_or(inner.len());
    if inner.starts_with(|c: char| c.is_ascii_digit()) && braces == 0 {
        end = 1;
    }
    let is_closed = braces == 0 || inner[end..].starts_with('}');
    (end > 0 && is_closed).then(|| (&inner[..end], end + braces))
}

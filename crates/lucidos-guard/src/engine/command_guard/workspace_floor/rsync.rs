//! Which folders an `rsync` empties: the destination of a `--delete`, and each
//! source of a move.

use super::variables::{Value, Variables};
use super::words::{
    fill_variables, with_split_references, with_unread_as_words, Fill, ANY_PATH, FIELD_BREAK,
    MAX_LIST_DEPTH, OUTPUT, OUTPUT_BREAK, REFERENCE, SPLITS, SPLIT_REFERENCE,
};
use crate::engine::command_guard as guard;
use std::cell::Cell;
use std::sync::LazyLock;

/// Every option that takes a value, from the manual of rsync 3.5.2 plus the
/// aliases its parser accepts. The value is the next word unless `=` glues it.
const VALUE_OPTIONS: &[&str] = &[
    "address",
    "backup-dir",
    "block-size",
    "bwlimit",
    "cc",
    "checksum-choice",
    "checksum-seed",
    "chmod",
    "chown",
    "compare-dest",
    "compress-choice",
    "compress-level",
    "compress-threads",
    "config",
    "confine-root",
    "contimeout",
    "copy-as",
    "copy-dest",
    "debug",
    "dparam",
    "early-input",
    "exclude",
    "exclude-from",
    "files-from",
    "filter",
    "groupmap",
    "iconv",
    "include",
    "include-from",
    "info",
    "link-dest",
    "log-file",
    "log-file-format",
    "log-format",
    "max-alloc",
    "max-delete",
    "max-size",
    "min-size",
    "modify-window",
    "nice",
    "only-write-batch",
    "out-format",
    "outbuf",
    "partial-dir",
    "password-file",
    "port",
    "protocol",
    "read-batch",
    "remote-option",
    "rsh",
    "rsync-path",
    "skip-compress",
    "sockopts",
    "stderr",
    "stop-after",
    "stop-at",
    "suffix",
    "temp-dir",
    "time-limit",
    "timeout",
    "usermap",
    "write-batch",
    "zc",
    "zl",
    "zt",
];

/// Every option that takes no value. A `--no-…` form counts as one too.
const FLAG_OPTIONS: &[&str] = &[
    "8-bit-output",
    "acls",
    "append",
    "append-verify",
    "archive",
    "atimes",
    "backup",
    "blocking-io",
    "checksum",
    "compress",
    "copy-devices",
    "copy-dirlinks",
    "copy-links",
    "copy-unsafe-links",
    "crtimes",
    "cvs-exclude",
    "daemon",
    "del",
    "delay-symlinks",
    "delay-updates",
    "delete",
    "delete-after",
    "delete-before",
    "delete-delay",
    "delete-during",
    "delete-excluded",
    "delete-missing-args",
    "devices",
    "dirs",
    "drop-D",
    "dry-run",
    "executability",
    "existing",
    "fake-super",
    "force",
    "from0",
    "fsync",
    "fuzzy",
    "group",
    "hard-links",
    "help",
    "human-readable",
    "i-d",
    "i-r",
    "ignore-errors",
    "ignore-existing",
    "ignore-missing-args",
    "ignore-non-existing",
    "ignore-times",
    "inc-recursive",
    "inplace",
    "insecure-links",
    "ipv4",
    "ipv6",
    "itemize-changes",
    "keep-dirlinks",
    "links",
    "list-only",
    "mkpath",
    "msgs2stderr",
    "munge-links",
    "new-compress",
    "numeric-ids",
    "old-args",
    "old-compress",
    "old-d",
    "old-dirs",
    "omit-dir-times",
    "omit-link-times",
    "one-file-system",
    "open-noatime",
    "owner",
    "partial",
    "perms",
    "preallocate",
    "progress",
    "protect-args",
    "prune-empty-dirs",
    "qsort",
    "quiet",
    "recursive",
    "relative",
    "remove-sent-files",
    "remove-source-files",
    "safe-links",
    "secluded-args",
    "sender",
    "server",
    "size-only",
    "sparse",
    "specials",
    "stats",
    "super",
    "times",
    "trust-sender",
    "update",
    "verbose",
    "version",
    "whole-file",
    "write-devices",
    "xattrs",
];

const SHORT_VALUE_OPTIONS: &str = "@BMTef";
const SHORT_FLAG_OPTIONS: &str = "0468aAbcCdDEFgHhIiJkKlLmnNoOpPqrRsStuUvVWxXyz";

/// The options that delete each source file once it is copied.
const MOVE_OPTIONS: &[&str] = &["--remove-sent-files", "--remove-source-files"];
/// The options that may leave some files of a source where they are.
/// `--exclude` alone is not one: a move with it still refuses.
const PICKING_OPTIONS: &[&str] = &[
    "files-from",
    "filter",
    "include",
    "include-from",
    "max-size",
    "min-size",
];
const SHORT_PICKING_OPTIONS: &str = "fF";

/// The folders the `rsync` in `command` may empty.
#[derive(Default)]
pub(super) struct Targets {
    /// Each folder with whether it is certainly the destination, read in full.
    pub(super) folders: Vec<(String, bool)>,
    /// True when the filled words passed their limit and were not read.
    pub(super) limit_reached: bool,
}

pub(super) fn targets(command: &str, bang_is_clobber: bool, variables: &Variables) -> Targets {
    let command = with_unread_as_words(&super::with_process_substitutions_as_paths(command));
    let words = |command: &str| super::floor_argv(command, bang_is_clobber);
    let argv = words(&command);
    let refs: Vec<_> = argv.iter().map(|w| w.text.as_str()).collect();
    let Some(count) = guard::head_candidates(&refs, guard::LookupPolicy::KeepLookups)
        .into_iter()
        .find_map(|(head, args)| (head == "rsync").then_some(args.len()))
    else {
        return Targets::default();
    };
    let marked = words(&with_split_references(&command));
    let argv = if marked.len() == argv.len() {
        marked
    } else {
        argv
    };
    let args = &argv[argv.len() - count..];
    // INVARIANT: bash splits an unquoted variable into words and zsh does not.
    // The guard cannot tell which shell runs, so both readings count.
    let read = |with_added| {
        [true, false].map(|splits| {
            let reader = Reader {
                variables,
                with_added,
                splits,
                room: Cell::new(super::MAX_READ_BYTES),
            };
            reader.words(args, false, 0)
        })
    };
    let surely_set = read(false);
    // INVARIANT: Only an option that is sure to run softens the verdict, so the
    // reading with the text of each `+=` softens nothing.
    let previews = surely_set
        .each_ref()
        .map(|words| words.as_deref().is_some_and(previews_delete));
    // The unsplit reading hides the options inside `$OPTS`.
    let spares_files = surely_set
        .iter()
        .flatten()
        .any(|words| arguments(words).spares_files);
    let with_added = variables.any_added_to().then(|| read(true));
    let mut found = Targets::default();
    for readings in std::iter::once(surely_set).chain(with_added) {
        for (words, previews) in readings.iter().zip(previews) {
            let emptied = words.as_deref().and_then(|words| {
                let arguments = arguments(words);
                let mut room = super::MAX_READ_BYTES;
                let mut emptied = destinations(&arguments, previews, &mut room)?;
                emptied.extend(sources(&arguments, spares_files, &mut room)?);
                Some(emptied)
            });
            let Some(emptied) = emptied else {
                found.limit_reached = true;
                continue;
            };
            for target in emptied {
                if !found.folders.contains(&target) {
                    found.folders.push(target);
                }
            }
        }
    }
    found
}

struct Word {
    text: String,
    /// False when some variable or command output in it has no known text.
    read_in_full: bool,
    /// True when nothing but unknown text is in it. It may then be a folder,
    /// an option, several words or none.
    unknown: bool,
    /// True when it is read as one word: it holds a quote or expands nothing.
    single: bool,
    /// True when the shell cannot split it, whatever its text is.
    surely_single: bool,
    /// True when some of its text came from a `+=`, which may not have run.
    added: bool,
    /// The words of each list it names.
    elements: Vec<Word>,
    /// True when it passes the words in `elements` and nothing else.
    is_list: bool,
}

/// How one shell reads the words of a command.
struct Reader<'a> {
    variables: &'a Variables,
    /// Whether each `+=` ran.
    with_added: bool,
    /// Whether an unquoted variable is split into words.
    splits: bool,
    /// The bytes the filled words may still take. A reading past it is cut.
    room: Cell<usize>,
}

impl Reader<'_> {
    /// The words `args` pass, or `None` when the filled words pass
    /// `MAX_READ_BYTES` together. With `unquoted_list` they are the words of a
    /// list named without quotes, which a splitting shell splits once more.
    fn words(
        &self,
        args: &[guard::ShellWord],
        unquoted_list: bool,
        depth: usize,
    ) -> Option<Vec<Word>> {
        // A list word was filled when its list was assigned. A name left in it
        // is unknown text, or a list that `elements` reads.
        let assigned = Variables::default();
        let variables = if depth == 0 {
            self.variables
        } else {
            &assigned
        };
        let mut words = Vec::new();
        for arg in args {
            let expands = arg.expands || arg.text.contains(OUTPUT);
            let mut fill = if expands {
                let room = self.room.get();
                let fill = fill_variables(&arg.text, variables, self.with_added, room, self.splits);
                if fill.cut {
                    return None;
                }
                self.room.set(room - fill.text.len());
                fill
            } else {
                Fill {
                    text: arg.text.clone(),
                    known: true,
                    added: false,
                    cut: false,
                }
            };
            if self.splits {
                fill.text = fill.text.replace(SPLIT_REFERENCE, "");
            } else {
                fill.text = fill.text.replace(FIELD_BREAK, " ");
            }
            let quoted = arg.quoted && !unquoted_list;
            let texts: Vec<&str> = if quoted && !fill.text.contains(FIELD_BREAK) {
                vec![&fill.text]
            } else if self.splits {
                let breaks = |c: char| c == FIELD_BREAK || !quoted && c.is_whitespace();
                fill.text.split(breaks).filter(|t| !t.is_empty()).collect()
            } else if !fill.text.is_empty() {
                vec![&fill.text]
            } else {
                Vec::new()
            };
            for text in texts {
                // Text that names a list always counts as not known.
                let may_name_list = !fill.known && text.contains(['$', '[']);
                let (elements, is_list) = if may_name_list {
                    self.elements(text, !quoted, depth)?
                } else {
                    (Vec::new(), false)
                };
                let single = !expands || arg.quoted && !text.contains("[@]") && text != "$@";
                words.push(Word {
                    text: text.to_string(),
                    read_in_full: fill.known,
                    unknown: !fill.known && is_only_expansions(text),
                    single,
                    surely_single: single && !arg.expands_bare,
                    added: fill.added,
                    elements,
                    is_list,
                });
            }
        }
        Some(words)
    }

    /// The words of each list `text` names, and whether `text` is one list.
    /// `None` when they pass the room left or nest too deep.
    fn elements(&self, text: &str, unquoted: bool, depth: usize) -> Option<(Vec<Word>, bool)> {
        /// Group 1 or 3 names a variable, and group 2 is its subscript. A count
        /// such as `${#NAME[@]}` has no group.
        static NAMED: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(
                r"\$\{[#!][^}]*\}|\$\{?([A-Za-z_]\w*)(\[[^\]]*\])?|([A-Za-z_]\w*)\[[@*]\]",
            )
            .unwrap()
        });
        let mut elements = Vec::new();
        let mut names: Vec<&str> = Vec::new();
        for found in NAMED.captures_iter(text) {
            let whole_list = found
                .get(2)
                .is_none_or(|subscript| matches!(subscript.as_str(), "[@]" | "[*]"))
                || super::arguments::is_internal(found.get(0).map_or("", |all| all.as_str()));
            let Some(name) = found.get(1).or_else(|| found.get(3)).map(|n| n.as_str()) else {
                continue;
            };
            if !whole_list || names.contains(&name) {
                continue;
            }
            let Some(Value::List(list)) = self.variables.get(name, self.with_added) else {
                continue;
            };
            if depth >= MAX_LIST_DEPTH {
                return None;
            }
            names.push(name);
            let bytes: usize = list.iter().map(|word| word.text.len()).sum();
            self.room.set(self.room.get().checked_sub(bytes)?);
            elements.extend(self.words(list, unquoted, depth + 1)?);
        }
        let is_list = names.len() == 1 && list_name(text) == Some(names[0]);
        Some((elements, is_list))
    }
}

/// The variable whose list `text` passes and nothing else, as `${NAME[@]}` and
/// `${NAME[@]+"${NAME[@]}"}` do.
pub(super) fn list_name(text: &str) -> Option<&str> {
    static LIST: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"^(?:\$\{?(\w+)(?:\[[@*]\])?\}?",
            r"|\x1e\x1d?(\w+)\[[@*]\]:?\+\x1f*(\w+)\[[@*]\]\x1f*\x1e)$"
        ))
        .unwrap()
    });
    let found = LIST.captures(text)?;
    if let Some(name) = found.get(1) {
        return Some(name.as_str());
    }
    let (tested, passed) = (found.get(2)?.as_str(), found.get(3)?.as_str());
    (tested == passed).then_some(passed)
}

fn is_only_expansions(text: &str) -> bool {
    static EXPANSIONS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(&format!(
            r"^(?:{REFERENCE}|\x{{1e}}[^\x{{1e}}]*\x{{1e}}?)+$"
        ))
        .unwrap()
    });
    EXPANSIONS.is_match(text)
}

enum Takes {
    Nothing,
    NextWord,
    /// The option is on neither list, so the next word may be its value.
    Unlisted,
}

fn option_takes(option: &str) -> Takes {
    if let Some(name) = option.strip_prefix("--") {
        return if name.contains('=') || name.starts_with("no-") || FLAG_OPTIONS.contains(&name) {
            Takes::Nothing
        } else if VALUE_OPTIONS.contains(&name) {
            Takes::NextWord
        } else {
            Takes::Unlisted
        };
    }
    let mut unlisted = false;
    for (at, letter) in option.char_indices().skip(1) {
        let is_last = at + letter.len_utf8() == option.len();
        if SHORT_VALUE_OPTIONS.contains(letter) {
            return match (is_last, unlisted) {
                (false, _) => Takes::Nothing,
                (true, false) => Takes::NextWord,
                (true, true) => Takes::Unlisted,
            };
        }
        if !SHORT_FLAG_OPTIONS.contains(letter) {
            if is_last {
                return Takes::Unlisted;
            }
            unlisted = true;
        }
    }
    Takes::Nothing
}

struct Operand<'a> {
    word: &'a Word,
    /// True when it may be an option, an option value or nothing.
    doubtful: bool,
    /// True when no word before it can be a folder.
    first: bool,
}

impl Operand<'_> {
    /// True when it is a folder for sure, and its whole path was read.
    fn is_certain(&self) -> bool {
        !self.doubtful && self.word.read_in_full && !self.word.added
    }
}

/// Whether rsync runs with a delete option.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Deletes {
    No,
    /// A delete option may be a value, or sits in text the scan cannot read.
    Maybe,
    Yes,
}

struct Arguments<'a> {
    operands: Vec<Operand<'a>>,
    deletes: Deletes,
    /// True when an option, never an option value or operand, may ask for a
    /// dry run.
    previews: bool,
    /// True when an option inside a list may ask for a dry run.
    list_previews: bool,
    /// True when an option, in that same sense, may leave source files alone.
    spares_files: bool,
    /// True when an option removes the source files, or unread text may.
    moves: bool,
    /// True when the last word is an option that may take one more word.
    ends_open: bool,
}

fn arguments(words: &[Word]) -> Arguments<'_> {
    let mut found = Arguments {
        operands: Vec::new(),
        deletes: Deletes::No,
        previews: false,
        list_previews: false,
        spares_files: false,
        moves: false,
        ends_open: false,
    };
    let mut takes = Takes::Nothing;
    let mut after_unknown = false;
    // The last word is unknown, so it may be an option that takes this word.
    let mut follows_unknown = false;
    let mut options_ended = false;
    let mut folder_before = false;
    for word in words {
        let may_be_value = matches!(takes, Takes::Unlisted) || after_unknown;
        let delete_may_be_value = may_be_value || follows_unknown;
        let is_value = matches!(takes, Takes::NextWord);
        takes = Takes::Nothing;
        after_unknown = false;
        follows_unknown = false;
        if hides_delete(word) {
            found.deletes = found.deletes.max(Deletes::Maybe);
        }
        let may_be_several = !word.single && !word.read_in_full;
        let list = arguments_of_list(word);
        let holds_no_option = options_ended || is_value && word.surely_single;
        if !holds_no_option {
            let list_moves = list.as_ref().is_some_and(|list| list.moves);
            found.moves |= list_moves || has_unread_move(word);
        }
        if let Some(list) = list.as_ref() {
            let in_place = word.is_list && !options_ended && !is_value;
            let list_deletes = if in_place && !delete_may_be_value {
                list.deletes
            } else {
                list.deletes.min(Deletes::Maybe)
            };
            found.deletes = found.deletes.max(list_deletes);
            if in_place {
                found.list_previews |= list.previews || list.list_previews;
                found.spares_files |= list.spares_files;
            }
        }
        if is_value {
            follows_unknown = word.unknown && !word.single;
            after_unknown = follows_unknown && !found.operands.is_empty();
            folder_before |= may_be_several;
        } else if !options_ended && word.text == "--" {
            options_ended = true;
        } else if !options_ended && word.text.len() > 1 && word.text.starts_with('-') {
            if is_delete_option(&word.text) {
                found.deletes = found.deletes.max(if delete_may_be_value {
                    Deletes::Maybe
                } else {
                    Deletes::Yes
                });
            }
            takes = option_takes(&word.text);
            found.previews |= may_be_dry_run(&word.text);
            found.spares_files |= spares_files(&word.text);
            found.moves |= MOVE_OPTIONS.contains(&word.text.as_str());
            folder_before |= may_be_several;
        } else {
            // That mark stands for all of another value, so no word follows it.
            follows_unknown = word.unknown && word.text != ANY_PATH;
            after_unknown = word.unknown && !found.operands.is_empty();
            found.operands.push(Operand {
                word,
                doubtful: word.unknown || may_be_value,
                first: !folder_before,
            });
            folder_before |=
                !(word.is_list && list.is_none_or(|list| holds_no_folder(word, &list)));
        }
    }
    found.ends_open = !matches!(takes, Takes::Nothing);
    found
}

fn is_delete_option(text: &str) -> bool {
    text == "--del" || text.starts_with("--delete")
}

/// How rsync reads the words of the list that `word` names.
fn arguments_of_list(word: &Word) -> Option<Arguments<'_>> {
    (!word.elements.is_empty()).then(|| arguments(&word.elements))
}

/// True when the list `word` surely passes options and their values alone.
fn holds_no_folder(word: &Word, list: &Arguments<'_>) -> bool {
    list.operands.is_empty()
        && !list.ends_open
        && word.elements.iter().all(|element| element.read_in_full)
}

/// The words in the lists `word` names that may be folders. `None` when they
/// pass `room` bytes, which they take from it.
fn listed_folders(word: &Word, room: &mut usize) -> Option<Vec<String>> {
    let Some(list) = arguments_of_list(word) else {
        return Some(Vec::new());
    };
    let mut folders = Vec::new();
    for operand in &list.operands {
        *room = room.checked_sub(operand.word.text.len())?;
        folders.push(operand.word.text.clone());
        folders.extend(output_words(&operand.word.text, room)?);
        folders.extend(listed_folders(operand.word, room)?);
    }
    Some(folders)
}

/// The parts of `word` that may each be a word of their own once its unread
/// text is known. `${PRUNE:+--delete}` holds one after its `:+`.
fn unread_parts(word: &Word) -> impl Iterator<Item = &str> {
    word.text
        .split([OUTPUT, OUTPUT_BREAK, '}'])
        .filter(|_| !word.read_in_full)
}

fn has_unread_move(word: &Word) -> bool {
    unread_parts(word).any(|part| MOVE_OPTIONS.iter().any(|option| part.ends_with(option)))
}

/// True when `word` is a delete option, or holds one in its unread part.
fn may_delete(word: &Word) -> bool {
    is_delete_option(&word.text) || hides_delete(word)
}

/// True when a delete that `words` ask for may be a dry run.
///
/// INVARIANT: A preview option inside a list softens only a delete option
/// inside a list. A plain `--delete` keeps its refusal.
fn previews_delete(words: &[Word]) -> bool {
    let arguments = arguments(words);
    arguments.previews || arguments.list_previews && !words.iter().any(may_delete)
}

/// True when the option `text` may be `--dry-run` or a short option run
/// holding `-n`. A preview deletes nothing, so its destination asks.
fn may_be_dry_run(text: &str) -> bool {
    if let Some(name) = text.strip_prefix("--") {
        return name.len() >= 2 && "dry-run".starts_with(name);
    }
    text.strip_prefix('-').is_some_and(|letters| {
        letters
            .chars()
            .take_while(|letter| !SHORT_VALUE_OPTIONS.contains(*letter))
            .any(|letter| letter == 'n')
    })
}

/// True when the unread part of `word` holds a delete option, as
/// `${PRUNE:+--delete}` does.
fn hides_delete(word: &Word) -> bool {
    unread_parts(word).any(|part| {
        part.find("--del")
            .is_some_and(|at| is_delete_option(&part[at..]))
    })
}

/// True when the option `text` surely previews, or picks single files. A run of
/// short options counts up to its first letter that is no flag.
fn spares_files(text: &str) -> bool {
    if let Some(name) = text.strip_prefix("--") {
        let name = name.split('=').next().unwrap_or(name);
        return PICKING_OPTIONS.contains(&name) || may_be_dry_run(text);
    }
    let letters = text.strip_prefix('-').unwrap_or(text);
    let spares = |letter| letter == 'n' || SHORT_PICKING_OPTIONS.contains(letter);
    letters
        .chars()
        .find(|letter| spares(*letter) || !SHORT_FLAG_OPTIONS.contains(*letter))
        .is_some_and(spares)
}

/// INVARIANT: Step back over each doubtful last word to the first certain
/// folder. Any of them may be the destination, so each one asks. The first
/// folder can only be a source, and with no destination rsync deletes nothing.
/// A delete option the scan cannot place makes every folder ask (ADR 0804).
/// `None` when the output words pass `room` bytes, which they take from it.
fn destinations(
    arguments: &Arguments<'_>,
    previews: bool,
    room: &mut usize,
) -> Option<Vec<(String, bool)>> {
    if arguments.deletes == Deletes::No {
        return Some(Vec::new());
    }
    let operands = &arguments.operands;
    let mut found = Vec::new();
    for (index, operand) in operands.iter().enumerate().rev() {
        let is_last = index + 1 == operands.len();
        let is_source = index == 0 || operand.first && !is_last;
        if !is_source || is_last {
            if !is_source {
                let certain = arguments.deletes == Deletes::Yes
                    && is_last
                    && operand.is_certain()
                    && !previews;
                found.push((operand.word.text.clone(), certain));
            }
            let listed = listed_folders(operand.word, room)?;
            let sources = usize::from(is_source).min(listed.len());
            found.extend(
                output_words(&operand.word.text, room)?
                    .into_iter()
                    .chain(listed.into_iter().skip(sources))
                    .map(|text| (text, false)),
            );
        }
        if !operand.doubtful {
            break;
        }
    }
    Some(found)
}

/// The folders a move takes the files out of: every operand but the last.
///
/// INVARIANT: A doubtful last word may be nothing, so the operand before it may
/// be the destination. Only the first operand is a source in any case.
fn sources(
    arguments: &Arguments<'_>,
    spares_files: bool,
    room: &mut usize,
) -> Option<Vec<(String, bool)>> {
    if !arguments.moves {
        return Some(Vec::new());
    }
    let mut found = Vec::new();
    let mut destination_follows = false;
    let mut is_last = true;
    for operand in arguments.operands.iter().rev() {
        let mut inner = output_words(&operand.word.text, room)?;
        inner.extend(listed_folders(operand.word, room)?);
        if is_last && operand.word.surely_single {
            inner.clear();
        } else if is_last {
            inner.pop();
        } else {
            let certain =
                operand.is_certain() && (operand.first || destination_follows) && !spares_files;
            found.push((operand.word.text.clone(), certain));
        }
        found.extend(inner.into_iter().map(|text| (text, false)));
        destination_follows |= !operand.doubtful;
        is_last = false;
    }
    Some(found)
}

/// The words of each command output in `text`: `$(echo <folder>)` names its
/// folder there. A word follows the fixed text before the first output, so
/// `"/srv/$(date)/$(git -C . rev-parse HEAD)"` names folders inside `/srv`.
/// Outside quotes, the shell may split any word off as an operand of its own.
/// `None` when the words pass `room` bytes, which they take from it.
fn output_words(text: &str, room: &mut usize) -> Option<Vec<String>> {
    let mut found = Vec::new();
    let mut push = |head: &str, output: &str| {
        *room = room.checked_sub(head.len() + output.len())?;
        let word = format!("{head}{output}");
        if !word.starts_with('-') {
            found.push(word);
        }
        Some(())
    };
    let mut parts = text.split(OUTPUT);
    let prefix = parts.next().unwrap_or_default();
    for (index, part) in parts.enumerate() {
        if index % 2 == 0 {
            let (part, splits) = match part.strip_prefix(SPLITS) {
                Some(part) => (part, true),
                None => (part, false),
            };
            for output in part.split(OUTPUT_BREAK).filter(|output| !output.is_empty()) {
                push(prefix, output)?;
                if splits && !prefix.is_empty() {
                    push("", output)?;
                }
            }
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{create_workspace, wrong_verdicts};
    use super::super::{Catastrophe, REASON};
    use super::*;
    use std::path::Path;

    /// The commands whose verdict differs from `expected`, run beside a
    /// workspace called `my-workspace` and an `empty` folder.
    fn wrong(commands: &[String], expected: Option<Catastrophe>) -> Vec<String> {
        let temp = tempfile::tempdir().unwrap();
        create_workspace(temp.path(), "my-workspace");
        std::fs::create_dir(temp.path().join("empty")).unwrap();
        wrong_in(temp.path(), commands, expected)
    }

    fn wrong_in(cwd: &Path, commands: &[String], expected: Option<Catastrophe>) -> Vec<String> {
        let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
        wrong_verdicts(&commands, cwd, expected)
            .into_iter()
            .map(String::from)
            .collect()
    }

    fn owned(commands: &[&str]) -> Vec<String> {
        commands.iter().map(|c| c.to_string()).collect()
    }

    #[test]
    fn a_value_option_never_hides_the_emptied_workspace() {
        let mut forms: Vec<String> = Vec::new();
        for name in VALUE_OPTIONS {
            forms.push(format!("--{name} value"));
            forms.push(format!("--{name}=value"));
        }
        for letter in SHORT_VALUE_OPTIONS.chars() {
            forms.push(format!("-{letter} value"));
            forms.push(format!("-{letter}value"));
            forms.push(format!("-avz{letter} value"));
        }
        let commands: Vec<String> = forms
            .iter()
            .flat_map(|form| {
                [
                    format!("rsync -a --delete {form} empty/ my-workspace/"),
                    format!("rsync -a --delete empty/ {form} my-workspace/"),
                    format!("rsync -a --delete empty/ my-workspace/ {form}"),
                ]
            })
            .collect();
        let wrong = wrong(&commands, Some(Catastrophe::Proven(REASON)));
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_flag_option_takes_no_folder_as_its_value() {
        let mut flags: Vec<String> = FLAG_OPTIONS.iter().map(|f| format!("--{f}")).collect();
        flags.extend(SHORT_FLAG_OPTIONS.chars().map(|f| format!("-{f}")));
        flags.extend(owned(&["--no-perms", "-avz", "--"]));
        let commands: Vec<String> = flags
            .iter()
            .filter(|flag| !matches!(flag.as_str(), "--dry-run" | "-n"))
            .flat_map(|flag| {
                [
                    format!("rsync --delete {flag} empty/ my-workspace/"),
                    format!("rsync --delete empty/ {flag} my-workspace/"),
                ]
            })
            .collect();
        let wrong = wrong(&commands, Some(Catastrophe::Proven(REASON)));
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}

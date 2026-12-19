//! Newest-first, budgeted reading of one log directory. Queries and bundles
//! both read here, so they skip the same history and report it the same way.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::ops::ControlFlow;
use std::path::Path;

use chrono::{DateTime, Utc};

use super::writer::{self, Record, SegmentFile, SegmentKind};

/// A reader opens older segments only while their sizes, summed, stay
/// within this. A segment is at most `writer::SEGMENT_MAX_BYTES`.
pub const SCAN_BUDGET_BYTES: u64 = 32 * 1024 * 1024;

pub const MAX_LINE_BYTES: usize = 128 * 1024;

const LISTING_ATTEMPTS: usize = 3;

/// Orders records that share a timestamp: a later segment, then a later line,
/// sorts after.
pub type RecordKey = (DateTime<Utc>, usize, u64);

pub enum Item {
    Record {
        key: RecordKey,
        record: Record,
    },
    /// Not JSON, or a record whose timestamp does not parse.
    Invalid,
    TooLong,
}

pub struct Window {
    pub since: DateTime<Utc>,
    pub until: DateTime<Utc>,
    /// Lines older than this are past retention, and readers never see them.
    pub retained_from: DateTime<Utc>,
}

#[derive(Debug, Default)]
pub struct Outcome {
    /// Set when older segments went unread, by the budget or by a listing
    /// that kept changing. Every record after it sits in a scanned segment.
    pub covered_from: Option<DateTime<Utc>>,
    pub oldest_record: Option<DateTime<Utc>>,
    oldest_unselected: Option<DateTime<Utc>>,
    pub scanned_bytes: u64,
    pub present: bool,
    pub errors: Vec<io::Error>,
}

impl Outcome {
    /// The earliest time this source covers completely.
    pub fn coverage_start(&self, window: &Window) -> Option<DateTime<Utc>> {
        let oldest = self
            .oldest_record
            .into_iter()
            .chain(self.oldest_unselected)
            .min()?;
        Some(
            oldest
                .max(window.retained_from)
                .max(self.covered_from.unwrap_or(oldest)),
        )
    }
}

struct Opened {
    segment: SegmentFile,
    rank: usize,
    file: File,
}

/// Visits the records of every segment that overlaps the window, newest
/// segment first. A visitor's `Break` stops only the current segment.
pub fn scan(
    dir: &Path,
    window: &Window,
    budget: u64,
    mut visit: impl FnMut(Item) -> ControlFlow<()>,
) -> io::Result<Outcome> {
    let directory = open_directory(dir)?;
    let mut outcome = Outcome::default();
    let (opened, listed) = open_stable(&directory, dir, window, &mut outcome)?;
    outcome.present = !listed.is_empty() || !opened.is_empty();
    outcome.oldest_unselected = listed
        .iter()
        .filter(|segment| !segment.overlaps(window.since, window.until))
        .filter(|segment| segment.last.is_none_or(|last| last >= window.retained_from))
        .filter_map(|segment| segment.first.or(segment.last))
        .min();
    let mut line = Vec::new();
    let mut skipped = Vec::new();
    for opened in opened.into_iter().rev() {
        let size = match opened.file.metadata() {
            Ok(metadata) => metadata.len(),
            Err(e) => {
                outcome.errors.push(e);
                continue;
            }
        };
        if !skipped.is_empty() || outcome.scanned_bytes + size > budget {
            skipped.push(opened.segment);
            continue;
        }
        outcome.scanned_bytes += size;
        let mut reader = BufReader::new(opened.file.take(size));
        let mut line_no = 0;
        loop {
            let item = match next_line(&mut reader, &mut line) {
                Ok(None) => break,
                Ok(Some(LineRead::TooLong)) => Item::TooLong,
                Ok(Some(LineRead::Line)) => match parse(&line) {
                    Some((ts, _)) if ts < window.retained_from => continue,
                    Some((ts, record)) => {
                        outcome.oldest_record =
                            Some(outcome.oldest_record.map_or(ts, |oldest| oldest.min(ts)));
                        Item::Record {
                            key: (ts, opened.rank, line_no),
                            record,
                        }
                    }
                    None => Item::Invalid,
                },
                Err(e) => {
                    outcome.errors.push(e);
                    break;
                }
            };
            line_no += 1;
            if visit(item).is_break() {
                break;
            }
        }
    }
    let skipped_until = skipped
        .iter()
        .map(|segment| match segment.kind {
            SegmentKind::Active => Some(window.until),
            _ => segment.last,
        })
        .max()
        .flatten();
    outcome.covered_from = outcome.covered_from.max(skipped_until);
    Ok(outcome)
}

fn parse(line: &[u8]) -> Option<(DateTime<Utc>, Record)> {
    let record = serde_json::from_slice::<Record>(line).ok()?;
    Some((record.ts.parse().ok()?, record))
}

/// Opens every selected segment, then lists again. A rotation renames the
/// active file, and an open handle still reads the renamed file. So an
/// unchanged listing means every record in the window has a handle.
fn open_stable(
    directory: &File,
    dir: &Path,
    window: &Window,
    outcome: &mut Outcome,
) -> io::Result<(Vec<Opened>, Vec<SegmentFile>)> {
    let mut listed = writer::list_segments(dir)?;
    #[cfg(test)]
    after_first_listing();
    for attempt in 1..=LISTING_ATTEMPTS {
        let mut errors = Vec::new();
        let opened = open_selected(directory, dir, window, &listed, &mut errors);
        #[cfg(test)]
        after_opening(attempt);
        let again = writer::list_segments(dir)?;
        let settled = names(&again) == names(&listed);
        if settled || attempt == LISTING_ATTEMPTS {
            outcome.errors.extend(errors);
            if !settled {
                outcome.covered_from = unopened_until(directory, dir, &opened, &again, window);
            }
            return Ok((opened, again));
        }
        listed = again;
    }
    unreachable!("the last attempt returns")
}

#[cfg(test)]
thread_local! {
    /// Runs once between the first listing and the opens, so a test can
    /// rotate the log exactly there.
    pub(crate) static AFTER_FIRST_LISTING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs after each attempt's opens with the attempt number, so a test can
    /// change the log between the opens and the next listing.
    pub(crate) static AFTER_OPENING: std::cell::RefCell<Option<OpeningHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
type OpeningHook = Box<dyn FnMut(usize)>;

#[cfg(test)]
pub(crate) const LAST_LISTING_ATTEMPT: usize = LISTING_ATTEMPTS;

#[cfg(test)]
fn after_first_listing() {
    if let Some(hook) = AFTER_FIRST_LISTING.with(|hook| hook.borrow_mut().take()) {
        hook();
    }
}

#[cfg(test)]
fn after_opening(attempt: usize) {
    AFTER_OPENING.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(attempt);
        }
    });
}

fn names(listed: &[SegmentFile]) -> Vec<&str> {
    listed.iter().map(|segment| segment.name.as_str()).collect()
}

fn unopened_until(
    directory: &File,
    dir: &Path,
    opened: &[Opened],
    listed: &[SegmentFile],
    window: &Window,
) -> Option<DateTime<Utc>> {
    listed
        .iter()
        .filter(|segment| segment.overlaps(window.since, window.until))
        .filter(|segment| !has_handle(directory, dir, opened, &segment.name))
        .map(|segment| match segment.kind {
            SegmentKind::Active => Some(window.until),
            _ => segment.last,
        })
        .max()
        .flatten()
}

/// Matches by file identity, never by name: a rotation leaves a new file
/// under the active name, and the old handle reads the renamed one.
fn has_handle(directory: &File, dir: &Path, opened: &[Opened], name: &str) -> bool {
    match open_segment(directory, dir, name) {
        Ok(Some(current)) => opened.iter().any(|o| same_file(&o.file, &current)),
        Ok(None) | Err(_) => false,
    }
}

/// Oldest first. The active file is always tried, even when the listing
/// skipped it, so a symlink planted there fails as unreadable.
fn open_selected(
    directory: &File,
    dir: &Path,
    window: &Window,
    listed: &[SegmentFile],
    errors: &mut Vec<io::Error>,
) -> Vec<Opened> {
    let mut selected: Vec<SegmentFile> = listed
        .iter()
        .filter(|segment| segment.overlaps(window.since, window.until))
        .cloned()
        .collect();
    if !selected.iter().any(|s| s.kind == SegmentKind::Active) {
        selected.push(SegmentFile {
            name: writer::FILE_NAME.into(),
            kind: SegmentKind::Active,
            first: None,
            last: None,
            bytes: 0,
        });
    }
    let mut opened: Vec<Opened> = Vec::new();
    for (rank, segment) in selected.into_iter().enumerate() {
        match open_segment(directory, dir, &segment.name) {
            Ok(Some(file)) => {
                opened.retain(|earlier| !same_file(&earlier.file, &file));
                opened.push(Opened {
                    segment,
                    rank,
                    file,
                });
            }
            Ok(None) => {}
            Err(e) => errors.push(e),
        }
    }
    opened
}

enum LineRead {
    Line,
    TooLong,
}

/// Reads one line into `line` without ever holding more than
/// `MAX_LINE_BYTES` of it. A longer line is skipped through its newline.
fn next_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<Option<LineRead>> {
    line.clear();
    let mut too_long = false;
    let mut read_any = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(read_any.then_some(if too_long {
                LineRead::TooLong
            } else {
                LineRead::Line
            }));
        }
        read_any = true;
        let (chunk, used, done) = match available.iter().position(|&b| b == b'\n') {
            Some(at) => (&available[..at], at + 1, true),
            None => (available, available.len(), false),
        };
        if !too_long && line.len() + chunk.len() > MAX_LINE_BYTES {
            too_long = true;
            line.clear();
        } else if !too_long {
            line.extend_from_slice(chunk);
        }
        reader.consume(used);
        if done {
            return Ok(Some(if too_long {
                LineRead::TooLong
            } else {
                LineRead::Line
            }));
        }
    }
}

fn open_directory(dir: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    options.open(dir)
}

#[cfg(unix)]
fn open_segment(dir: &File, _path: &Path, name: &str) -> io::Result<Option<File>> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let name = std::ffi::CString::new(name).expect("segment names contain no NUL");
    // SAFETY: the directory handle and NUL-terminated name live through openat.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    let file = if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: openat returned a new descriptor owned by this function.
        Ok(unsafe { File::from_raw_fd(fd) })
    };
    checked_segment(file)
}

#[cfg(not(unix))]
fn open_segment(_dir: &File, path: &Path, name: &str) -> io::Result<Option<File>> {
    checked_segment(File::open(path.join(name)))
}

fn checked_segment(file: io::Result<File>) -> io::Result<Option<File>> {
    match file {
        Ok(file) if file.metadata()?.is_file() => Ok(Some(file)),
        Ok(_) => Err(io::Error::other("diagnostic segment is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn same_file(a: &File, b: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (a.metadata(), b.metadata()) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(_: &File, _: &File) -> bool {
    false
}

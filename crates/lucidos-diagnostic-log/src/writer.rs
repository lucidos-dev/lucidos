use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use super::{sanitize, Line};

pub const CHANNEL_CAPACITY: usize = 4096;

pub const SEGMENT_MAX_BYTES: u64 = 16 * 1024 * 1024;

pub const FILE_NAME: &str = "diagnostic-log.jsonl";

/// The one rotated segment the writer kept before rotation by age. Readers
/// still read it until it ages out.
pub const LEGACY_ROTATED_FILE_NAME: &str = "diagnostic-log.jsonl.1";

const ROTATED_PREFIX: &str = "diagnostic-log.";

const ROTATED_SUFFIX: &str = ".jsonl";

/// Readers see every line younger than this, and the writer prunes a
/// segment whose newest line is older.
pub const RETENTION: Duration = Duration::days(7);

/// Pruning deletes the oldest segments until the directory fits.
pub const DIR_CEILING_BYTES: u64 = 256 * 1024 * 1024;

/// A segment whose oldest line is this old rotates at the next tick, so no
/// segment spans more than about a day.
pub const ROTATE_AFTER: Duration = Duration::hours(24);

pub const MAINTAIN_EVERY: Duration = Duration::hours(1);

pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

const OWN_LABEL: &str = "DiagnosticLog";

pub enum Entry {
    Record(Pending),
    Flush(std::sync::mpsc::Sender<()>),
}

pub struct Pending {
    ts: DateTime<Utc>,
    label: &'static str,
    msg: String,
    cut: bool,
    line: Option<Line>,
}

impl Pending {
    fn classified(label: &'static str, line: Line) -> Self {
        let line = line.bounded();
        let msg = line.render(super::Destination::Owner);
        let (msg, cut) = sanitize::bound_raw(msg);
        Self {
            ts: Utc::now(),
            label,
            msg,
            cut,
            line: Some(line),
        }
    }

    fn into_record(self) -> Record {
        let mut record = Record::new(self.ts, self.label, &self.msg, self.cut);
        record.line = self.line;
        record
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub ts: String,
    pub pid: u32,
    pub label: String,
    pub msg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<Line>,
}

impl Record {
    pub fn render(&self, destination: super::Destination) -> String {
        match &self.line {
            Some(line) => line.render(destination),
            None if destination == super::Destination::Maintainer => "<unstructured line>".into(),
            None => sanitize::for_read(&self.msg),
        }
    }

    fn new(ts: DateTime<Utc>, label: &str, msg: &str, cut: bool) -> Self {
        Self {
            ts: ts.to_rfc3339_opts(SecondsFormat::Millis, true),
            pid: std::process::id(),
            label: label.to_string(),
            msg: sanitize::for_write(msg, cut),
            line: None,
        }
    }
}

pub struct Sink {
    tx: SyncSender<Entry>,
    dropped: Arc<AtomicU64>,
}

impl Sink {
    pub fn flush(&self, timeout: std::time::Duration) -> bool {
        let (tx, rx) = std::sync::mpsc::channel();
        self.tx.try_send(Entry::Flush(tx)).is_ok() && rx.recv_timeout(timeout).is_ok()
    }

    pub fn record_line(&self, label: &'static str, line: Line) {
        let entry = Entry::Record(Pending::classified(label, line));
        if let Err(TrySendError::Full(_)) = self.tx.try_send(entry) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record(&self, label: &'static str, msg: String) {
        let (msg, cut) = sanitize::bound_raw(msg);
        let entry = Entry::Record(Pending {
            ts: Utc::now(),
            label,
            msg,
            cut,
            line: None,
        });
        if let Err(TrySendError::Full(_)) = self.tx.try_send(entry) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub fn channel(capacity: usize) -> (Sink, Receiver<Entry>, Arc<AtomicU64>) {
    let (tx, rx) = sync_channel(capacity);
    let dropped = Arc::new(AtomicU64::new(0));
    let sink = Sink {
        tx,
        dropped: dropped.clone(),
    };
    (sink, rx, dropped)
}

pub fn ensure_real_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    if std::fs::symlink_metadata(dir)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} is a symlink or not a directory",
            dir.display()
        )))
    }
}

pub fn open_no_follow(path: &Path, options: &mut std::fs::OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn open_for_append(path: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    open_no_follow(path, &mut options)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SegmentKind {
    Legacy,
    Rotated { seq: u64 },
    Active,
}

/// One file of a log directory. `first` and `last` bound the record times
/// it holds. The active segment's span is still open, so it has no `last`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentFile {
    pub name: String,
    pub kind: SegmentKind,
    pub first: Option<DateTime<Utc>>,
    pub last: Option<DateTime<Utc>>,
    pub bytes: u64,
}

impl SegmentFile {
    /// The active segment always overlaps, because its span is still open.
    pub fn overlaps(&self, since: DateTime<Utc>, until: DateTime<Utc>) -> bool {
        self.kind == SegmentKind::Active
            || (self.last.is_none_or(|last| last >= since)
                && self.first.is_none_or(|first| first <= until))
    }
}

pub fn rotated_name(seq: u64, first: DateTime<Utc>, last: DateTime<Utc>) -> String {
    format!(
        "{ROTATED_PREFIX}{seq}.{}_{}{ROTATED_SUFFIX}",
        first.timestamp_millis(),
        last.timestamp_millis()
    )
}

fn parse_rotated(name: &str) -> Option<(u64, DateTime<Utc>, DateTime<Utc>)> {
    let middle = name
        .strip_prefix(ROTATED_PREFIX)?
        .strip_suffix(ROTATED_SUFFIX)?;
    let (seq, span) = middle.split_once('.')?;
    let (first, last) = span.split_once('_')?;
    Some((
        seq.parse().ok()?,
        DateTime::from_timestamp_millis(first.parse().ok()?)?,
        DateTime::from_timestamp_millis(last.parse().ok()?)?,
    ))
}

/// Every segment in `dir`, oldest first: the legacy file, rotated segments
/// by sequence, then the active file. Readers and pruning both list here.
pub fn list_segments(dir: &Path) -> io::Result<Vec<SegmentFile>> {
    let mut segments = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let metadata = match std::fs::symlink_metadata(entry.path()) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let bytes = metadata.len();
        let segment = if name == FILE_NAME {
            SegmentFile {
                name,
                kind: SegmentKind::Active,
                first: None,
                last: None,
                bytes,
            }
        } else if name == LEGACY_ROTATED_FILE_NAME {
            SegmentFile {
                name,
                kind: SegmentKind::Legacy,
                first: None,
                last: metadata.modified().ok().map(DateTime::<Utc>::from),
                bytes,
            }
        } else if let Some((seq, first, last)) = parse_rotated(&name) {
            SegmentFile {
                name,
                kind: SegmentKind::Rotated { seq },
                first: Some(first),
                last: Some(last),
                bytes,
            }
        } else {
            continue;
        };
        segments.push(segment);
    }
    segments.sort_by_key(|segment| segment.kind);
    Ok(segments)
}

fn record_time(line: &[u8]) -> Option<DateTime<Utc>> {
    #[derive(Deserialize)]
    struct Stamp {
        ts: String,
    }
    serde_json::from_slice::<Stamp>(line).ok()?.ts.parse().ok()
}

pub struct Segments {
    dir: PathBuf,
    file: File,
    size: u64,
    first: Option<DateTime<Utc>>,
    last: Option<DateTime<Utc>>,
    clock: Clock,
    maintained_at: Option<DateTime<Utc>>,
}

impl Segments {
    pub fn open(dir: &Path) -> io::Result<Self> {
        Self::open_with_clock(dir, Arc::new(Utc::now))
    }

    pub fn open_with_clock(dir: &Path, clock: Clock) -> io::Result<Self> {
        ensure_real_dir(dir)?;
        let file = open_for_append(&dir.join(FILE_NAME))?;
        let mut segments = Self {
            dir: dir.to_path_buf(),
            file,
            size: 0,
            first: None,
            last: None,
            clock,
            maintained_at: None,
        };
        segments.recover_bounds()?;
        segments.maintain()?;
        Ok(segments)
    }

    /// Producers stamp a record before the writer gets it, so the active
    /// segment's bounds come from the records it holds, not from the clock.
    fn recover_bounds(&mut self) -> io::Result<()> {
        use std::io::BufRead;
        self.size = self.file.metadata()?.len();
        self.first = None;
        self.last = None;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        let reader = io::BufReader::new(open_no_follow(&self.dir.join(FILE_NAME), &mut options)?);
        for line in reader.split(b'\n') {
            if let Some(ts) = record_time(&line?) {
                self.widen(ts);
            }
        }
        Ok(())
    }

    fn widen(&mut self, ts: DateTime<Utc>) {
        self.first = Some(self.first.map_or(ts, |first| first.min(ts)));
        self.last = Some(self.last.map_or(ts, |last| last.max(ts)));
    }

    pub fn append_line(&mut self, label: &'static str, line: Line) -> io::Result<()> {
        let pending = Pending::classified(label, line);
        let ts = pending.ts;
        let record = pending.into_record();
        let mut bytes = serde_json::to_vec(&record)?;
        bytes.push(b'\n');
        self.append(&bytes, ts)
    }

    pub(crate) fn append(&mut self, bytes: &[u8], ts: DateTime<Utc>) -> io::Result<()> {
        let len = bytes.len() as u64;
        if self.unlinked()? {
            self.reopen()?;
        } else if self.size > 0 && self.size + len > SEGMENT_MAX_BYTES {
            self.rotate()?;
        }
        self.maintain_if_due()?;
        self.file.write_all(bytes)?;
        self.size += len;
        self.widen(ts);
        Ok(())
    }

    #[cfg(unix)]
    fn unlinked(&self) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        Ok(self.file.metadata()?.nlink() == 0)
    }

    #[cfg(not(unix))]
    fn unlinked(&self) -> io::Result<bool> {
        Ok(false)
    }

    pub fn maintain_if_due(&mut self) -> io::Result<()> {
        let now = (self.clock)();
        if self
            .maintained_at
            .is_none_or(|at| now - at >= MAINTAIN_EVERY || now < at)
        {
            self.maintain()?;
        }
        Ok(())
    }

    fn maintain(&mut self) -> io::Result<()> {
        let now = (self.clock)();
        self.maintained_at = Some(now);
        if self.size > 0 && self.first.is_some_and(|first| now - first >= ROTATE_AFTER) {
            return self.rotate();
        }
        self.prune(now)
    }

    fn rotate(&mut self) -> io::Result<()> {
        ensure_real_dir(&self.dir)?;
        let now = (self.clock)();
        let listed = list_segments(&self.dir)?;
        let seq = listed
            .iter()
            .filter_map(|segment| match segment.kind {
                SegmentKind::Rotated { seq } => Some(seq),
                _ => None,
            })
            .max()
            .map_or(1, |seq| seq + 1);
        let name = rotated_name(
            seq,
            self.first.unwrap_or(now),
            self.last.or(self.first).unwrap_or(now),
        );
        match std::fs::rename(self.dir.join(FILE_NAME), self.dir.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        self.reopen()?;
        self.prune(now)
    }

    /// Deletes every rotated segment older than `RETENTION`, then the oldest
    /// until the directory fits `DIR_CEILING_BYTES`. The active file stays.
    fn prune(&mut self, now: DateTime<Utc>) -> io::Result<()> {
        let mut listed = list_segments(&self.dir)?;
        let expired = now - RETENTION;
        let mut kept = Vec::new();
        for segment in listed.drain(..) {
            let old = segment.kind != SegmentKind::Active
                && segment.last.is_some_and(|last| last < expired);
            if old {
                remove_segment(&self.dir, &segment.name)?;
            } else {
                kept.push(segment);
            }
        }
        let mut total: u64 = kept.iter().map(|segment| segment.bytes).sum();
        for segment in &kept {
            if total <= DIR_CEILING_BYTES || segment.kind == SegmentKind::Active {
                break;
            }
            remove_segment(&self.dir, &segment.name)?;
            total -= segment.bytes;
        }
        Ok(())
    }

    fn reopen(&mut self) -> io::Result<()> {
        ensure_real_dir(&self.dir)?;
        self.file = open_for_append(&self.dir.join(FILE_NAME))?;
        self.recover_bounds()
    }
}

fn remove_segment(dir: &Path, name: &str) -> io::Result<()> {
    match std::fs::remove_file(dir.join(name)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn drain(rx: Receiver<Entry>, mut segments: Segments, dropped: &AtomicU64) {
    let mut failing = false;
    let tick = MAINTAIN_EVERY.to_std().expect("a positive tick");
    loop {
        let entry = match rx.recv_timeout(tick) {
            Ok(Entry::Record(entry)) => entry,
            Ok(Entry::Flush(done)) => {
                let _ = done.send(());
                continue;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Err(e) = segments.maintain_if_due() {
                    crate::stderr::host_error(&format!(
                        "[DiagnosticLog] cannot rotate or prune the diagnostic log: {e}"
                    ));
                }
                continue;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let ts = entry.ts;
        let mut records = Vec::with_capacity(2);
        let lost = dropped.swap(0, Ordering::Relaxed);
        if lost > 0 {
            records.push(Record::new(
                entry.ts,
                OWN_LABEL,
                &format!("dropped {lost} lines"),
                false,
            ));
        }
        records.push(entry.into_record());
        let mut bytes = Vec::new();
        for record in &records {
            if serde_json::to_writer(&mut bytes, record).is_ok() {
                bytes.push(b'\n');
            }
        }
        match segments.append(&bytes, ts) {
            Ok(()) => failing = false,
            Err(e) if !failing => {
                failing = true;
                crate::stderr::host_error(&format!(
                    "[DiagnosticLog] cannot append to the diagnostic log: {e}"
                ));
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(dir: &Path, name: &str) -> Vec<Record> {
        std::fs::read_to_string(dir.join(name))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn an_entry_lands_as_one_sanitized_json_line() {
        let tmp = tempfile::tempdir().unwrap();
        let (sink, rx, dropped) = channel(8);
        sink.record(
            "Voice",
            "token ghp_Ab3dEf6hIj9kLm2nOp5qRs8tUv1wXy4zAb7d\nnext".into(),
        );
        drop(sink);
        drain(rx, Segments::open(tmp.path()).unwrap(), &dropped);
        let lines = records(tmp.path(), FILE_NAME);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].label, "Voice");
        assert_eq!(lines[0].pid, std::process::id());
        assert_eq!(lines[0].msg, "token ghp_[REDACTED]\nnext");
        assert!(lines[0].ts.ends_with('Z'), "{}", lines[0].ts);
        chrono::DateTime::parse_from_rfc3339(&lines[0].ts).unwrap();
    }

    #[test]
    fn a_full_channel_drops_the_line_and_the_writer_records_the_count() {
        let tmp = tempfile::tempdir().unwrap();
        let (sink, rx, dropped) = channel(1);
        sink.record("A", "kept".into());
        sink.record("A", "lost one".into());
        sink.record("A", "lost two".into());
        assert_eq!(dropped.load(Ordering::Relaxed), 2);
        let writer_dropped = dropped.clone();
        let writer = std::thread::spawn(move || {
            drain(rx, Segments::open(tmp.path()).unwrap(), &writer_dropped);
            tmp
        });
        drop(sink);
        let tmp = writer.join().unwrap();
        let msgs: Vec<String> = records(tmp.path(), FILE_NAME)
            .into_iter()
            .map(|r| format!("{} {}", r.label, r.msg))
            .collect();
        assert_eq!(msgs, ["DiagnosticLog dropped 2 lines", "A kept"]);
    }

    fn names(dir: &Path) -> Vec<String> {
        list_segments(dir)
            .unwrap()
            .into_iter()
            .map(|segment| segment.name)
            .collect()
    }

    struct FakeClock(Arc<std::sync::Mutex<DateTime<Utc>>>);

    impl FakeClock {
        fn at(start: DateTime<Utc>) -> Self {
            Self(Arc::new(std::sync::Mutex::new(start)))
        }

        fn clock(&self) -> Clock {
            let now = self.0.clone();
            Arc::new(move || *now.lock().unwrap())
        }

        fn now(&self) -> DateTime<Utc> {
            *self.0.lock().unwrap()
        }

        fn advance(&self, by: Duration) {
            *self.0.lock().unwrap() += by;
        }
    }

    fn start() -> DateTime<Utc> {
        "2030-01-01T00:00:00Z".parse().unwrap()
    }

    fn stamped(ts: DateTime<Utc>, msg: &str) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(&Record::new(ts, "Test", msg, false)).unwrap();
        bytes.push(b'\n');
        bytes
    }

    #[test]
    fn a_full_segment_rotates_into_a_named_older_segment() {
        let tmp = tempfile::tempdir().unwrap();
        let mut segments = Segments::open(tmp.path()).unwrap();
        let line = vec![b'x'; 1024 * 1024];
        for _ in 0..40 {
            segments.append(&line, Utc::now()).unwrap();
        }
        let listed = list_segments(tmp.path()).unwrap();
        let kinds: Vec<SegmentKind> = listed.iter().map(|segment| segment.kind).collect();
        assert_eq!(
            kinds,
            [
                SegmentKind::Rotated { seq: 1 },
                SegmentKind::Rotated { seq: 2 },
                SegmentKind::Active
            ]
        );
        for segment in &listed {
            assert!(segment.bytes <= SEGMENT_MAX_BYTES, "{segment:?}");
        }
    }

    #[test]
    fn a_daily_write_rotates_by_age_and_drops_week_old_segments() {
        let tmp = tempfile::tempdir().unwrap();
        let clock = FakeClock::at(start());
        let mut segments = Segments::open_with_clock(tmp.path(), clock.clock()).unwrap();
        segments
            .append(&stamped(clock.now(), "day 0"), clock.now())
            .unwrap();
        for day in 1..=8 {
            clock.advance(Duration::days(1));
            let line = stamped(clock.now(), &format!("day {day}"));
            segments.append(&line, clock.now()).unwrap();
        }
        let listed = list_segments(tmp.path()).unwrap();
        assert_eq!(listed.len(), 8, "{:?}", names(tmp.path()));
        assert_eq!(listed[0].first, Some(start() + Duration::days(1)));
        let active = std::fs::read_to_string(tmp.path().join(FILE_NAME)).unwrap();
        assert_eq!(active.lines().count(), 1);
        assert!(active.contains("day 8"));
    }

    #[test]
    fn the_hourly_tick_prunes_a_quiet_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let clock = FakeClock::at(start());
        let old = rotated_name(
            1,
            start() - Duration::days(7),
            start() - Duration::hours(167),
        );
        std::fs::write(
            tmp.path().join(&old),
            stamped(start() - Duration::days(7), "old"),
        )
        .unwrap();
        let mut segments = Segments::open_with_clock(tmp.path(), clock.clock()).unwrap();
        assert_eq!(names(tmp.path()), [old, FILE_NAME.to_string()]);
        clock.advance(Duration::minutes(30));
        segments.maintain_if_due().unwrap();
        assert_eq!(names(tmp.path()).len(), 2, "not due before the hour");
        clock.advance(Duration::hours(1));
        segments.maintain_if_due().unwrap();
        assert_eq!(names(tmp.path()), [FILE_NAME]);
    }

    #[test]
    fn a_quiet_active_segment_rotates_on_the_tick_and_ages_out() {
        let tmp = tempfile::tempdir().unwrap();
        let clock = FakeClock::at(start());
        let mut segments = Segments::open_with_clock(tmp.path(), clock.clock()).unwrap();
        segments
            .append(&stamped(clock.now(), "lonely"), clock.now())
            .unwrap();
        clock.advance(Duration::hours(25));
        segments.maintain_if_due().unwrap();
        assert_eq!(
            list_segments(tmp.path()).unwrap()[0].kind,
            SegmentKind::Rotated { seq: 1 }
        );
        clock.advance(Duration::days(7));
        segments.maintain_if_due().unwrap();
        assert_eq!(names(tmp.path()), [FILE_NAME]);
    }

    #[test]
    fn rotations_at_one_instant_and_after_a_clock_step_back_keep_every_segment() {
        let tmp = tempfile::tempdir().unwrap();
        let clock = FakeClock::at(start());
        let mut segments = Segments::open_with_clock(tmp.path(), clock.clock()).unwrap();
        for round in 0..3 {
            if round == 2 {
                clock.advance(-Duration::hours(2));
            }
            segments
                .append(
                    &stamped(clock.now(), &format!("round {round}")),
                    clock.now(),
                )
                .unwrap();
            segments.size = SEGMENT_MAX_BYTES;
        }
        segments
            .append(&stamped(clock.now(), "last"), clock.now())
            .unwrap();
        let listed = list_segments(tmp.path()).unwrap();
        let seqs: Vec<SegmentKind> = listed.iter().map(|segment| segment.kind).collect();
        assert_eq!(
            seqs,
            [
                SegmentKind::Rotated { seq: 1 },
                SegmentKind::Rotated { seq: 2 },
                SegmentKind::Rotated { seq: 3 },
                SegmentKind::Active
            ]
        );
    }

    #[test]
    fn a_reopened_writer_names_the_segment_after_records_it_held_before() {
        let tmp = tempfile::tempdir().unwrap();
        let clock = FakeClock::at(start());
        let early = start() - Duration::minutes(10);
        {
            let mut segments = Segments::open_with_clock(tmp.path(), clock.clock()).unwrap();
            segments.append(&stamped(early, "before"), early).unwrap();
        }
        clock.advance(Duration::hours(2));
        let mut segments = Segments::open_with_clock(tmp.path(), clock.clock()).unwrap();
        segments
            .append(&stamped(clock.now(), "after"), clock.now())
            .unwrap();
        segments.size = SEGMENT_MAX_BYTES;
        segments
            .append(&stamped(clock.now(), "next"), clock.now())
            .unwrap();
        let rotated = &list_segments(tmp.path()).unwrap()[0];
        assert_eq!(rotated.first, Some(early));
        assert_eq!(rotated.last, Some(clock.now()));
        assert!(rotated.overlaps(early - Duration::minutes(1), early + Duration::minutes(1)));
    }

    #[test]
    fn pruning_keeps_the_directory_under_its_ceiling() {
        let tmp = tempfile::tempdir().unwrap();
        let clock = FakeClock::at(start());
        for seq in 1..=20u64 {
            let at = start() - Duration::hours(40 - seq as i64);
            let path = tmp.path().join(rotated_name(seq, at, at));
            std::fs::File::create(path)
                .unwrap()
                .set_len(SEGMENT_MAX_BYTES)
                .unwrap();
        }
        Segments::open_with_clock(tmp.path(), clock.clock()).unwrap();
        let listed = list_segments(tmp.path()).unwrap();
        let total: u64 = listed.iter().map(|segment| segment.bytes).sum();
        assert!(total <= DIR_CEILING_BYTES, "{total}");
        assert_eq!(listed[0].kind, SegmentKind::Rotated { seq: 5 });
    }

    #[test]
    fn a_deleted_or_moved_segment_is_reopened() {
        let tmp = tempfile::tempdir().unwrap();
        let mut segments = Segments::open(tmp.path()).unwrap();
        segments.append(b"before\n", Utc::now()).unwrap();
        std::fs::remove_file(tmp.path().join(FILE_NAME)).unwrap();
        segments.append(b"after delete\n", Utc::now()).unwrap();
        let current = tmp.path().join(FILE_NAME);
        assert_eq!(std::fs::read_to_string(&current).unwrap(), "after delete\n");

        std::fs::rename(&current, tmp.path().join("moved")).unwrap();
        segments.size = SEGMENT_MAX_BYTES;
        segments.append(b"after move\n", Utc::now()).unwrap();
        assert_eq!(std::fs::read_to_string(&current).unwrap(), "after move\n");
    }

    #[cfg(unix)]
    #[test]
    fn the_writer_refuses_a_symlinked_dir_or_file() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("target.log"), "untouched").unwrap();

        let linked_dir = tmp.path().join("linked-dir");
        std::os::unix::fs::symlink(&outside, &linked_dir).unwrap();
        assert!(Segments::open(&linked_dir).is_err());

        let real_dir = tmp.path().join("real-dir");
        std::fs::create_dir(&real_dir).unwrap();
        std::os::unix::fs::symlink(outside.join("target.log"), real_dir.join(FILE_NAME)).unwrap();
        assert!(Segments::open(&real_dir).is_err());
        assert_eq!(
            std::fs::read_to_string(outside.join("target.log")).unwrap(),
            "untouched"
        );
    }
}

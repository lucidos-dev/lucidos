//! Prove Claude Code can find the same transcript before publishing a new cwd.
//! The gateway never runs Claude Code, uses its credentials, or opens other profiles.
use super::{postgres, BoxError, GatewayState, Workspace};
#[cfg(target_os = "macos")]
use crate::cleanup_process::CleanupCommand;
use lucidos_home::claude_transcript::project_key;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;

const BINDINGS_SQL: &str = include_str!("workspace_native_resume.sql");
const MAX_PROJECT_KEY: usize = 200;
const MAX_TRANSCRIPT: u64 = 256 * 1024 * 1024;
const MAX_RECORD: u64 = 16 * 1024 * 1024;
#[cfg(target_os = "macos")]
const LSOF: &str = "/usr/sbin/lsof";

#[cfg(test)]
pub(super) type TestQuery =
    std::sync::Arc<dyn Fn(&str, &str) -> Result<String, BoxError> + Send + Sync>;

#[derive(Deserialize)]
pub(super) struct Binding {
    pub(super) thread_id: String,
    pub(super) session_id: String,
    sequence: i64,
    pin_sequence: Option<i64>,
    profile: Option<PathBuf>,
    explicit: Option<bool>,
    bound_profile: Option<PathBuf>,
    worktree: Option<PathBuf>,
    app_id: Option<String>,
    exact_cwd: bool,
}

impl GatewayState {
    pub(super) fn native_resume_bindings(&self, ws: &Workspace) -> Result<Vec<Binding>, BoxError> {
        // Inspect only the managed database the gateway would open. If an old
        // URL hasn't been imported and that database is absent, the query fails.
        let database = postgres::database_name(&ws.id)?;
        let query = || {
            postgres::cleanup_query_database(
                &self.inner.pg_backend,
                self.app_data(),
                &database,
                BINDINGS_SQL,
            )
        };
        #[cfg(not(test))]
        let output = query();
        #[cfg(test)]
        let output = {
            let fixture = self.inner.relocation_query.lock().unwrap().clone();
            fixture.map_or_else(query, |f| f(&database, BINDINGS_SQL))
        };
        // Do not pass psql output, database diagnostics, or native IDs to logs.
        let output =
            output.map_err(|_| "managed database unavailable for Claude Code verification")?;
        let rows: Vec<Binding> = serde_json::from_str(&output)
            .map_err(|_| "managed database has unreadable Claude Code bindings")?;
        if rows.iter().any(|row| {
            !is_uuid(&row.thread_id)
                || row.session_id.is_empty()
                || row.session_id.contains('\0')
                || row.sequence <= 0
                || row.pin_sequence.is_some_and(|n| n <= 0)
        }) {
            return Err("managed database has invalid Claude Code bindings".into());
        }
        Ok(rows)
    }
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

pub(super) struct MovePaths<'a> {
    pub(super) recorded_source: &'a Path,
    pub(super) source: &'a Path,
    pub(super) present: &'a Path,
    pub(super) target: &'a Path,
}

// Deliberately carry only static reasons. Filesystem and JSON diagnostics
// can carry profile paths, session IDs or transcript contents. A blocking
// process is named by pid and executable name only: its arguments can carry
// prompts, paths or tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Blocker {
    reason: &'static str,
    hard: bool,
    process: Option<Process>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Process {
    pid: u32,
    command: String,
}

impl Process {
    const MAX_COMMAND: usize = 32;

    fn new(pid: u32, command: &[u8]) -> Self {
        let command: String = String::from_utf8_lossy(command)
            .trim_end_matches('\n')
            .chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .take(Self::MAX_COMMAND)
            .collect();
        Self {
            pid,
            command: if command.is_empty() {
                "unknown".into()
            } else {
                command
            },
        }
    }
}

impl Blocker {
    fn busy() -> Self {
        Self::hard(
            "a native session may still be running or cannot be checked",
            None,
        )
    }

    fn running(process: Process) -> Self {
        Self::hard(
            "a process is using the workspace or the native session",
            Some(process),
        )
    }

    #[cfg(target_os = "linux")]
    fn hidden_claude(process: Process) -> Self {
        Self::hard("a Claude Code process cannot be checked", Some(process))
    }

    #[cfg(target_os = "linux")]
    fn unreadable(process: Process) -> Self {
        Self::hard("a process cannot be checked", Some(process))
    }

    fn hard(reason: &'static str, process: Option<Process>) -> Self {
        Self {
            reason,
            hard: true,
            process,
        }
    }
}

impl From<&'static str> for Blocker {
    fn from(reason: &'static str) -> Self {
        Self {
            reason,
            hard: false,
            process: None,
        }
    }
}

impl From<io::Error> for Blocker {
    fn from(_: io::Error) -> Self {
        "cannot access the verified profile, cwd or transcript".into()
    }
}

impl std::fmt::Display for Blocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Claude Code resume could not be verified: {}",
            self.reason
        )?;
        match &self.process {
            Some(Process { pid, command }) => write!(f, " (pid {pid}, {command})"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for Blocker {}

pub(super) fn preserve(rows: &[Binding], paths: &MovePaths<'_>) -> Result<(), BoxError> {
    for row in rows {
        preserve_binding(row, paths, true)?;
    }
    Ok(())
}

pub(super) struct Unverified<'a> {
    pub(super) binding: &'a Binding,
    pub(super) reason: &'static str,
}

pub(super) fn assess<'a>(
    rows: &'a [Binding],
    paths: &MovePaths<'_>,
) -> Result<Vec<Unverified<'a>>, BoxError> {
    require_workspace_idle(paths.present)?;
    let mut affected = Vec::new();
    for row in rows {
        if let Err(blocker) = preserve_binding(row, paths, false) {
            if blocker.hard {
                return Err(blocker.into());
            }
            affected.push(Unverified {
                binding: row,
                reason: blocker.reason,
            });
        }
    }
    Ok(affected)
}

pub(super) fn preserve_verified(
    rows: &[Binding],
    paths: &MovePaths<'_>,
    unverified: &[Unverified<'_>],
) -> Result<(), BoxError> {
    for row in rows {
        if !unverified
            .iter()
            .any(|item| std::ptr::eq(item.binding, row))
        {
            preserve_binding(row, paths, true)?;
        }
    }
    require_workspace_idle(paths.present)?;
    Ok(())
}

fn preserve_binding(row: &Binding, paths: &MovePaths<'_>, publish: bool) -> Result<(), Blocker> {
    let worktree = row.old_worktree(paths.recorded_source)?;
    let mut old_cwd = worktree;
    if !row.exact_cwd {
        if let Some(app) = &row.app_id {
            if !crate::registry::is_valid_id(app) {
                return Err("invalid app cwd".into());
            }
            old_cwd = old_cwd.join("data/apps").join(app);
        }
    }
    if !absolute(&old_cwd) {
        return Err("invalid recorded cwd".into());
    }
    let Some(suffix) = relative_to(&old_cwd, paths.recorded_source)
        .or_else(|| relative_to(&old_cwd, paths.source))
    else {
        // A verified physical external cwd remains where it was. Do not inspect
        // its profile or try to infer an internal binding from its basename.
        physical(&old_cwd)?;
        return Ok(());
    };
    let cwd = paths.present.join(suffix);
    physical(&cwd)?;
    let target_cwd = paths.target.join(suffix);
    let profile = row.verified_profile()?;
    let projects = owner_directory(&profile.join("projects"))?;
    let source = source_transcript(&projects, &old_cwd, paths, suffix, &row.session_id)?;
    let target_dir = projects.join(verified_key(&target_cwd)?);
    let source_dir = source.parent().ok_or("missing transcript directory")?;
    if source_dir == target_dir {
        return Err("Claude Code project keys collide".into());
    }
    // The verified native format is a self-contained JSONL. Do not claim a
    // complete copy if this session refers to its own separate project data.
    for dir in [source_dir, &target_dir] {
        match fs::symlink_metadata(dir.join(&row.session_id)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err("native session has separate project data".into()),
        }
    }
    match fs::symlink_metadata(&target_dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if publish {
                lucidos_home::create_new_storage_root(&target_dir)?;
                File::open(&projects)?.sync_all()?;
            }
        }
        Err(e) => return Err(e.into()),
        Ok(_) => {
            owner_directory(&target_dir)?;
        }
    }
    let mut temp = if publish {
        let dir = owner_directory(&target_dir)?;
        let file = tempfile::NamedTempFile::new_in(dir)?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        Some(file)
    } else {
        None
    };
    let mut sink = io::sink();
    let writer: &mut dyn Write = match temp.as_mut() {
        Some(file) => file,
        None => &mut sink,
    };
    let (digest, source_meta) = validated_copy(&source, row, &old_cwd, paths, suffix, writer)?;
    require_idle(&cwd, &source)?;
    if !unchanged(&source_meta, &fs::symlink_metadata(&source)?) {
        return Err(Blocker::busy());
    }
    let target = target_dir.join(format!("{}.jsonl", row.session_id));
    if let Some(temp) = temp {
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(&target) {
            Ok(_) => {}
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                verified_copy(&target, digest, &source_meta)?.sync_all()?;
            }
            Err(e) => return Err(e.error.into()),
        }
        File::open(&target_dir)?.sync_all()?;
    } else {
        match fs::symlink_metadata(&target) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => {
                verified_copy(&target, digest, &source_meta)?;
            }
        }
    }
    Ok(())
}

fn verified_copy(target: &Path, digest: [u8; 32], source_meta: &Metadata) -> Result<File, Blocker> {
    let (mut existing, meta) = open_transcript(target)?;
    let mut hash = Sha256::new();
    io::copy(&mut (&mut existing).take(MAX_TRANSCRIPT + 1), &mut hash)?;
    if meta.mode() & 0o777 != 0o600
        || meta.len() != source_meta.len()
        || hash.finalize()[..] != digest
        || !unchanged(&meta, &existing.metadata()?)
        || !unchanged(&meta, &fs::symlink_metadata(target)?)
    {
        return Err("another transcript owns the destination".into());
    }
    Ok(existing)
}

impl Binding {
    fn old_worktree(&self, old_root: &Path) -> Result<PathBuf, Blocker> {
        if let Some(worktree) = &self.worktree {
            return Ok(worktree.to_owned());
        }
        if self.exact_cwd {
            return Err("waiting card has no cwd binding".into());
        }
        let short = &self.thread_id[..lucidos_home::SHORT_THREAD_ID_LEN];
        Ok(old_root
            .join(lucidos_home::WORKTREES_SUBPATH)
            .join(lucidos_home::thread_worktree_name(short)))
    }

    fn verified_profile(&self) -> Result<PathBuf, Blocker> {
        if !is_uuid(&self.session_id) {
            return Err("invalid Claude Code session ID".into());
        }
        let profile = self.profile.as_deref().ok_or("no recorded profile pin")?;
        if self.bound_profile.as_deref() != Some(profile) || self.pin_sequence.is_none() {
            return Err("session does not match its profile pin".into());
        }
        let default = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude"));
        // An unset variable denotes the current default directory. A legacy
        // pin at another path is unambiguously explicit, just as in AccountPin.
        match (self.explicit, default.as_deref()) {
            (Some(true), _) => {}
            (Some(false), Some(default)) if default == profile => {}
            (None, Some(default)) if default != profile => {}
            _ => return Err("uncertain Claude Code account profile".into()),
        }
        owner_directory(profile)
    }
}

fn absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

// The two names the OS gives tmp paths on macOS. Do not use canonicalize
// on the *historical* cwd: after publication it could belong to someone else.
fn relative_to<'a>(path: &'a Path, root: &Path) -> Option<&'a Path> {
    if let Ok(relative) = path.strip_prefix(root) {
        return Some(relative);
    }
    #[cfg(target_os = "macos")]
    {
        fn suffix(path: &Path) -> Option<&Path> {
            path.strip_prefix("/private/var")
                .or_else(|_| path.strip_prefix("/var"))
                .ok()
        }
        suffix(path)?.strip_prefix(suffix(root)?).ok()
    }
    #[cfg(not(target_os = "macos"))]
    None
}

fn physical(path: &Path) -> Result<PathBuf, Blocker> {
    if !absolute(path) || !fs::symlink_metadata(path)?.is_dir() {
        return Err("not a physical directory".into());
    }
    let disk = path.canonicalize()?;
    if disk != path && relative_to(&disk, path) != Some(Path::new("")) {
        return Err("directory aliases another path".into());
    }
    Ok(disk)
}

fn owner_directory(path: &Path) -> Result<PathBuf, Blocker> {
    let disk = physical(path)?;
    let meta = fs::symlink_metadata(&disk)?;
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err("profile directory is not controlled by its owner".into());
    }
    Ok(disk)
}

fn verified_key(path: &Path) -> Result<String, Blocker> {
    let key = project_key(path);
    if path.to_str().is_none_or(|s| !s.is_ascii()) || key.len() > MAX_PROJECT_KEY {
        return Err("Claude Code cwd encoding is unverified for this path".into());
    }
    Ok(key)
}

fn source_transcript(
    projects: &Path,
    cwd: &Path,
    paths: &MovePaths<'_>,
    suffix: &Path,
    sid: &str,
) -> Result<PathBuf, Blocker> {
    let mut found = None;
    for cwd in [
        cwd.to_path_buf(),
        paths.recorded_source.join(suffix),
        paths.source.join(suffix),
    ] {
        let dir = projects.join(verified_key(&cwd)?);
        match fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => {
                other?;
            }
        }
        let file = owner_directory(&dir)?.join(format!("{sid}.jsonl"));
        match fs::symlink_metadata(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => {
                other?;
            }
        }
        if found.as_ref() == Some(&file) {
            continue;
        }
        require_idle(&paths.present.join(suffix), &file)?;
        if found.is_some() {
            return Err("ambiguous source transcript".into());
        }
        found = Some(file);
    }
    found.ok_or_else(|| "native transcript is missing".into())
}

fn open_transcript(path: &Path) -> Result<(File, Metadata), Blocker> {
    let before = fs::symlink_metadata(path)?;
    if !before.is_file()
        || before.uid() != unsafe { libc::geteuid() }
        || before.nlink() != 1
        || before.mode() & 0o022 != 0
        || before.len() > MAX_TRANSCRIPT
    {
        return Err("unsafe transcript file".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !unchanged(&before, &file.metadata()?) {
        return Err("transcript changed while opening".into());
    }
    Ok((file, before))
}

fn unchanged(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.mode() == b.mode()
        && a.uid() == b.uid()
        && a.nlink() == b.nlink()
        && a.len() == b.len()
        && (a.mtime(), a.mtime_nsec(), a.ctime(), a.ctime_nsec())
            == (b.mtime(), b.mtime_nsec(), b.ctime(), b.ctime_nsec())
}

fn validated_copy(
    source: &Path,
    row: &Binding,
    cwd: &Path,
    paths: &MovePaths<'_>,
    suffix: &Path,
    temp: &mut dyn Write,
) -> Result<([u8; 32], Metadata), Blocker> {
    let (file, meta) = open_transcript(source)?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut saw_conversation = false;
    let mut hash = Sha256::new();
    let mut total = 0;
    loop {
        line.clear();
        let n = (&mut reader)
            .take(MAX_RECORD + 1)
            .read_until(b'\n', &mut line)? as u64;
        if n == 0 {
            break;
        }
        total += n;
        if n > MAX_RECORD || total > meta.len() || line.last() != Some(&b'\n') {
            return Err("incomplete or oversized transcript".into());
        }
        let entry: serde_json::Value = serde_json::from_slice(&line)
            .map_err(|_| "unreadable Claude Code transcript format")?;
        if entry
            .get("sessionId")
            .is_some_and(|v| v.as_str() != Some(&row.session_id))
        {
            return Err("transcript session does not match".into());
        }
        if matches!(entry["type"].as_str(), Some("user" | "assistant")) {
            let recorded = entry["cwd"]
                .as_str()
                .map(Path::new)
                .ok_or("missing native cwd")?;
            if !absolute(recorded)
                || !(recorded == cwd
                    || relative_to(recorded, paths.recorded_source) == Some(suffix)
                    || relative_to(recorded, paths.source) == Some(suffix))
                || entry["sessionId"].as_str() != Some(&row.session_id)
            {
                return Err("transcript cwd or session does not match".into());
            }
            saw_conversation = true;
        }
        hash.update(&line);
        temp.write_all(&line)?;
    }
    if total != meta.len() || !unchanged(&meta, &reader.get_ref().metadata()?) {
        return Err(Blocker::busy());
    }
    if !saw_conversation {
        return Err("missing Claude Code conversation".into());
    }
    Ok((hash.finalize().into(), meta))
}

// A stand-alone Claude Code process need not hold Lucidos's owner lock.
// Check both the session file and cwd, because appends need not hold an fd
// open between turns.
#[cfg(target_os = "macos")]
fn require_idle(cwd: &Path, transcript: &Path) -> Result<(), Blocker> {
    for (path, cwd_only) in [(cwd, true), (transcript, false)] {
        let mut cmd = Command::new(LSOF);
        // `-w` keeps lsof warnings off stderr: any stderr output counts as busy.
        cmd.args(["-S2", "-w", "+c", "0", "-F0pc"]);
        if cwd_only {
            cmd.args(["-a", "-d", "cwd"]);
        }
        let out = cmd
            .arg("--")
            .arg(path)
            .cleanup_output()
            .map_err(|_| Blocker::busy())?;
        if out.status.code() == Some(1) && out.stdout.is_empty() && out.stderr.is_empty() {
            continue;
        }
        let user = lsof_processes(&out.stdout).into_iter().next();
        return Err(user.map_or_else(Blocker::busy, |(process, _)| Blocker::running(process)));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn require_workspace_idle(workspace: &Path) -> Result<(), Blocker> {
    use std::os::unix::ffi::OsStrExt;
    let owner = unsafe { libc::geteuid() }.to_string();
    let out = Command::new(LSOF)
        .args(["-S2", "+c", "0", "-a", "-u", &owner, "-d", "cwd", "-F0pcn"])
        .cleanup_output()
        .map_err(|_| Blocker::busy())?;
    if !out.status.success() || !out.stderr.is_empty() {
        return Err(Blocker::busy());
    }
    let user = lsof_processes(&out.stdout).into_iter().find(|(_, names)| {
        names.iter().any(|path| {
            relative_to(Path::new(std::ffi::OsStr::from_bytes(path)), workspace).is_some()
        })
    });
    match user {
        Some((process, _)) => Err(Blocker::running(process)),
        None => Ok(()),
    }
}

/// Group `lsof -F0` output into its process sets, each with its file names.
/// A process set begins at a `p` field. Each record line starts with a newline.
#[cfg(any(target_os = "macos", test))]
fn lsof_processes(stdout: &[u8]) -> Vec<(Process, Vec<&[u8]>)> {
    let mut processes: Vec<(Process, Vec<&[u8]>)> = Vec::new();
    for field in stdout.split(|&b| b == 0) {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        let Some((&tag, value)) = field.split_first() else {
            continue;
        };
        match (tag, processes.last_mut()) {
            (b'p', _) => {
                if let Some(pid) = std::str::from_utf8(value).ok().and_then(|s| s.parse().ok()) {
                    processes.push((Process::new(pid, b""), Vec::new()));
                }
            }
            (b'c', Some((process, _))) => *process = Process::new(process.pid, value),
            (b'n', Some((_, names))) => names.push(value),
            _ => {}
        }
    }
    processes
}

#[cfg(target_os = "linux")]
fn require_workspace_idle(workspace: &Path) -> Result<(), Blocker> {
    require_process_idle(workspace, None)
}

#[cfg(target_os = "linux")]
fn require_idle(cwd: &Path, transcript: &Path) -> Result<(), Blocker> {
    require_process_idle(cwd, Some(transcript))
}

#[cfg(target_os = "linux")]
fn require_process_idle(cwd: &Path, transcript: Option<&Path>) -> Result<(), Blocker> {
    require_processes_idle_in(Path::new("/proc"), cwd, transcript)
}

// Procfs answers ESRCH, not NotFound, when a task is reaped after its file opened.
#[cfg(target_os = "linux")]
fn vanished(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

#[cfg(target_os = "linux")]
fn require_processes_idle_in(
    proc_root: &Path,
    cwd: &Path,
    transcript: Option<&Path>,
) -> Result<(), Blocker> {
    fn inode(path: &Path) -> io::Result<(u64, u64)> {
        let meta = fs::metadata(path)?;
        Ok((meta.dev(), meta.ino()))
    }
    // An exited thread hides its cwd and fd entries from its own user, yet can
    // hold nothing open. Its `stat` stays world-readable, so its state is the
    // proof. The other threads of its process answer for themselves.
    // The task name may hold any bytes, so the field after its last `)` decides.
    fn exited(task: &Path) -> bool {
        match fs::read(task.join("stat")) {
            Ok(stat) => stat_shows_exited(&stat),
            Err(e) => vanished(&e),
        }
    }
    fn stat_shows_exited(stat: &[u8]) -> bool {
        let Some(name_end) = stat.iter().rposition(|&b| b == b')') else {
            return false;
        };
        let state = stat[name_end + 1..]
            .split(u8::is_ascii_whitespace)
            .find(|field| !field.is_empty());
        matches!(state, Some(b"Z" | b"X"))
    }
    // Processes and descriptors can close during the walk. A vanished entry
    // isn't a writer. Any other error is no proof.
    fn present<T>(result: io::Result<T>) -> Result<Option<T>, Blocker> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(e) if vanished(&e) => Ok(None),
            Err(_) => Err(Blocker::busy()),
        }
    }
    struct Task<'a> {
        dir: PathBuf,
        pid: u32,
        process: &'a Path,
    }
    impl Task<'_> {
        fn name(&self) -> Process {
            let comm = fs::read(self.process.join("comm")).unwrap_or_default();
            Process::new(self.pid, &comm)
        }
        // A thread that exited while it was probed fails with a permission
        // error. A live thread with other credentials hides its entries too.
        fn live<T>(&self, result: io::Result<T>) -> Result<Option<T>, Blocker> {
            match result {
                Err(e) if !vanished(&e) => self.require_hidden_idle().map(|()| None),
                result => present(result),
            }
        }
        // Only a Claude Code writer can break the transcript copy, and the
        // world-readable cmdline is the one hint left. ADR 0876 has the
        // trade-off. An unreadable or empty cmdline proves nothing.
        fn require_hidden_idle(&self) -> Result<(), Blocker> {
            if exited(&self.dir) {
                return Ok(());
            }
            match fs::read(self.dir.join("cmdline")) {
                Err(e) if vanished(&e) => Ok(()),
                Ok(cmdline) if names_claude_code(&cmdline) => {
                    Err(Blocker::hidden_claude(self.name()))
                }
                Ok(cmdline) if cmdline.iter().any(|&b| b != 0) => Ok(()),
                _ if exited(&self.dir) => Ok(()),
                _ => Err(Blocker::unreadable(self.name())),
            }
        }
        fn require_idle(
            &self,
            cwd: &Path,
            transcript_inode: Option<(u64, u64)>,
        ) -> Result<(), Blocker> {
            let task_cwd = self.live(fs::read_link(self.dir.join("cwd")))?;
            if task_cwd.is_some_and(|path| path.starts_with(cwd)) {
                return Err(Blocker::running(self.name()));
            }
            let Some(transcript_inode) = transcript_inode else {
                return Ok(());
            };
            let Some(fds) = self.live(fs::read_dir(self.dir.join("fd")))? else {
                return Ok(());
            };
            for fd in fds {
                let Some(fd) = self.live(fd)? else {
                    continue;
                };
                if self.live(inode(&fd.path()))? == Some(transcript_inode) {
                    return Err(Blocker::running(self.name()));
                }
            }
            Ok(())
        }
    }
    let cwd = cwd.canonicalize().map_err(|_| Blocker::busy())?;
    let transcript_inode = transcript
        .map(inode)
        .transpose()
        .map_err(|_| Blocker::busy())?;
    let owner = unsafe { libc::geteuid() };
    // No lsof package is needed on a minimal headless Linux installation.
    for process in fs::read_dir(proc_root).map_err(|_| Blocker::busy())? {
        let process = process.map_err(|_| Blocker::busy())?;
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let dir = process.path();
        if present(fs::metadata(&dir))?.is_none_or(|meta| meta.uid() != owner) {
            continue;
        }
        // An exited leader shows no cwd and no fds while its other threads
        // still run, so every thread answers for itself.
        let Some(tasks) = present(fs::read_dir(dir.join("task")))? else {
            continue;
        };
        for task in tasks {
            let Some(task) = present(task)? else {
                continue;
            };
            let task = Task {
                dir: task.path(),
                pid,
                process: &dir,
            };
            task.require_idle(&cwd, transcript_inode)?;
        }
    }
    Ok(())
}

/// Whether a cmdline runs Claude Code: the program itself, or the script an
/// interpreter such as node runs. Covers the native and managed binaries, the
/// native installer's `claude/versions/<v>`, and the npm packages.
#[cfg(target_os = "linux")]
fn names_claude_code(cmdline: &[u8]) -> bool {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    fn names(arg: &[u8]) -> bool {
        let parts: Vec<&OsStr> = Path::new(OsStr::from_bytes(arg))
            .components()
            .filter_map(|c| match c {
                Component::Normal(part) => Some(part),
                _ => None,
            })
            .collect();
        let is = |part: Option<&&OsStr>, name: &str| part.is_some_and(|p| *p == name);
        let n = parts.len();
        is(parts.last(), "claude")
            || (n >= 3 && is(parts.get(n - 3), "claude") && is(parts.get(n - 2), "versions"))
            || parts.windows(2).any(|pair| {
                pair[0] == "@anthropic-ai"
                    && (pair[1] == "claude-code" || pair[1] == "claude-agent-sdk")
            })
    }
    let mut args = cmdline.split(|&b| b == 0).filter(|arg| !arg.is_empty());
    let Some(program) = args.next() else {
        return false;
    };
    // A process title may pack its arguments into one space-separated string.
    let title = program.split(|&b| b == b' ').next().unwrap_or(program);
    let script = args.find(|arg| !arg.starts_with(b"-"));
    [Some(program), Some(title), script]
        .into_iter()
        .flatten()
        .any(names)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    fn workspace() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("session.jsonl");
        fs::write(&transcript, "{}\n").unwrap();
        (dir, transcript)
    }

    fn wait_for_zombie(child: &Child) {
        let stat = format!("/proc/{}/stat", child.id());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !fs::read_to_string(&stat).is_ok_and(|s| s.contains(") Z ")) {
            assert!(Instant::now() < deadline, "child never became a zombie");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // Other processes on the host must not decide the verdict, so the scan sees
    // a process table holding only the child under test.
    fn scan_only(child: &Child, cwd: &Path, transcript: &Path) -> Result<(), Blocker> {
        let proc_root = tempfile::tempdir().unwrap();
        let pid = child.id().to_string();
        std::os::unix::fs::symlink(Path::new("/proc").join(&pid), proc_root.path().join(&pid))
            .unwrap();
        require_processes_idle_in(proc_root.path(), cwd, Some(transcript))
    }

    #[test]
    fn a_reaped_task_counts_as_vanished_but_a_denied_one_does_not() {
        assert!(vanished(&io::Error::from_raw_os_error(libc::ESRCH)));
        assert!(vanished(&io::Error::from_raw_os_error(libc::ENOENT)));
        assert!(!vanished(&io::Error::from_raw_os_error(libc::EACCES)));
    }

    #[test]
    fn an_exited_unreaped_process_is_not_a_writer() {
        let (dir, transcript) = workspace();
        let mut zombie = Command::new("true").spawn().unwrap();
        wait_for_zombie(&zombie);
        let result = scan_only(&zombie, dir.path(), &transcript);
        zombie.wait().unwrap();
        result.unwrap();
    }

    fn named(child: &Child, command: &str) -> Process {
        Process::new(child.id(), command.as_bytes())
    }

    #[test]
    fn a_live_process_in_the_workspace_blocks_by_name() {
        let (dir, transcript) = workspace();
        let mut sleeper = Command::new("sleep")
            .arg("30")
            .current_dir(dir.path())
            .spawn()
            .unwrap();
        let result = scan_only(&sleeper, dir.path(), &transcript);
        sleeper.kill().unwrap();
        sleeper.wait().unwrap();
        assert_eq!(result, Err(Blocker::running(named(&sleeper, "sleep"))));
    }

    #[test]
    fn a_live_process_holding_the_transcript_blocks_by_name() {
        let (dir, transcript) = workspace();
        let mut holder = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::from(File::open(&transcript).unwrap()))
            .spawn()
            .unwrap();
        let result = scan_only(&holder, dir.path(), &transcript);
        holder.kill().unwrap();
        holder.wait().unwrap();
        assert_eq!(result, Err(Blocker::running(named(&holder, "sleep"))));
    }

    // A fake process table stands in for a leader thread that hides its cwd.
    // Only its world-readable `stat` and `cmdline` can then decide.
    enum Cmdline<'a> {
        Readable(&'a [u8]),
        Unreadable,
    }

    fn fake_leader(proc_root: &Path, name: &[u8], state: char, cmdline: Cmdline<'_>) -> PathBuf {
        let process = proc_root.join("42");
        let leader = process.join("task").join("42");
        fs::create_dir_all(leader.join("cwd")).unwrap();
        let mut stat = b"42 (".to_vec();
        stat.extend_from_slice(name);
        stat.extend_from_slice(format!(") {state} 1 1 1 0 -1 0\n").as_bytes());
        fs::write(leader.join("stat"), stat).unwrap();
        fs::write(process.join("comm"), [name, b"\n"].concat()).unwrap();
        match cmdline {
            Cmdline::Readable(bytes) => fs::write(leader.join("cmdline"), bytes).unwrap(),
            Cmdline::Unreadable => fs::create_dir(leader.join("cmdline")).unwrap(),
        }
        process
    }

    fn scan_hidden(name: &[u8], state: char, cmdline: Cmdline<'_>) -> Result<(), Blocker> {
        let (dir, transcript) = workspace();
        let proc_root = tempfile::tempdir().unwrap();
        fake_leader(proc_root.path(), name, state, cmdline);
        require_processes_idle_in(proc_root.path(), dir.path(), Some(&transcript))
    }

    fn fake(name: &str) -> Process {
        Process::new(42, name.as_bytes())
    }

    // The leader exited and hides its entries. Its worker still runs.
    fn scan_with_worker_in(worker_cwd: impl FnOnce(&Path) -> PathBuf) -> Result<(), Blocker> {
        let (dir, transcript) = workspace();
        let proc_root = tempfile::tempdir().unwrap();
        let process = fake_leader(proc_root.path(), b"claude", 'Z', Cmdline::Readable(b""));
        let worker = process.join("task").join("43");
        fs::create_dir_all(&worker).unwrap();
        std::os::unix::fs::symlink(worker_cwd(dir.path()), worker.join("cwd")).unwrap();
        fs::create_dir(worker.join("fd")).unwrap();
        require_processes_idle_in(proc_root.path(), dir.path(), Some(&transcript))
    }

    #[test]
    fn a_worker_thread_in_the_workspace_blocks_after_its_leader_exits() {
        let result = scan_with_worker_in(Path::to_path_buf);
        assert_eq!(result, Err(Blocker::running(fake("claude"))));
    }

    #[test]
    fn a_worker_thread_elsewhere_does_not_block_after_its_leader_exits() {
        scan_with_worker_in(|workspace| workspace.parent().unwrap().to_path_buf()).unwrap();
    }

    #[test]
    fn a_hidden_claude_code_process_blocks_by_name() {
        let result = scan_hidden(b"claude", 'S', Cmdline::Readable(b"claude\0--resume\0"));
        assert_eq!(result, Err(Blocker::hidden_claude(fake("claude"))));
    }

    #[test]
    fn a_hidden_node_running_claude_code_blocks() {
        let cmdline =
            b"node\0--no-warnings\0/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js\0";
        let result = scan_hidden(b"node", 'S', Cmdline::Readable(cmdline));
        assert_eq!(result, Err(Blocker::hidden_claude(fake("node"))));
    }

    #[test]
    fn a_hidden_process_of_another_program_does_not_block() {
        scan_hidden(b"sleep", 'S', Cmdline::Readable(b"sleep\x00600\x00")).unwrap();
    }

    #[test]
    fn a_hidden_process_with_an_unreadable_cmdline_blocks_by_name() {
        let result = scan_hidden(b"hidden", 'S', Cmdline::Unreadable);
        assert_eq!(result, Err(Blocker::unreadable(fake("hidden"))));
    }

    #[test]
    fn a_hidden_process_with_an_empty_cmdline_blocks_by_name() {
        let result = scan_hidden(b"hidden", 'S', Cmdline::Readable(b""));
        assert_eq!(result, Err(Blocker::unreadable(fake("hidden"))));
    }

    #[test]
    fn a_hidden_process_with_a_zeroed_cmdline_blocks_by_name() {
        let result = scan_hidden(b"hidden", 'S', Cmdline::Readable(b"\0\0\0"));
        assert_eq!(result, Err(Blocker::unreadable(fake("hidden"))));
    }

    #[test]
    fn a_hidden_zombie_is_not_a_writer_even_as_claude_code() {
        scan_hidden(b"claude", 'Z', Cmdline::Readable(b"claude\0")).unwrap();
    }

    #[test]
    fn a_zombie_with_a_non_utf8_name_is_not_a_writer() {
        scan_hidden(b"bad) \xff name", 'Z', Cmdline::Unreadable).unwrap();
    }

    #[test]
    fn claude_code_is_recognized_in_each_install_form() {
        for cmdline in [
            &b"claude\0"[..],
            b"/home/u/.local/bin/claude\0-p\0hi\0",
            b"/home/u/.lucidos/claude-code/releases/r1/claude/claude\0--verbose\0",
            b"/home/u/.local/share/claude/versions/2.1.3\0",
            b"node\0/usr/local/bin/claude\0",
            b"node\0/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js\0",
            b"node\0/srv/app/node_modules/@anthropic-ai/claude-agent-sdk/cli.js\0",
            b"claude --input-format stream-json\0",
        ] {
            assert!(names_claude_code(cmdline), "{}", cmdline.escape_ascii());
        }
    }

    #[test]
    fn other_programs_are_not_claude_code() {
        for cmdline in [
            &b""[..],
            b"\0\0",
            b"sleep\x00600\0",
            b"/bin/zsh\0-c\0source /home/u/.claude/shell-snapshots/s.sh && claude\0",
            b"chrome\0--user-data-dir=/home/u/.config/claude\0",
            b"tmux\0new\0-s\0claude\0",
            b"sg\0docker\0-c\0claude\0",
            b"/opt/claude-desktop/electron\0",
        ] {
            assert!(!names_claude_code(cmdline), "{}", cmdline.escape_ascii());
        }
    }
}

#[cfg(test)]
mod naming_tests {
    use super::*;

    #[test]
    fn a_process_name_keeps_no_control_bytes_and_stays_short() {
        assert_eq!(Process::new(7, b"vim\n").command, "vim");
        assert_eq!(Process::new(7, b"a\x1b[2Jb\xff").command, "a?[2Jb\u{fffd}");
        assert_eq!(Process::new(7, b"").command, "unknown");
        let long = Process::new(7, &[b'x'; 100]).command;
        assert_eq!(long.chars().count(), Process::MAX_COMMAND);
    }

    #[test]
    fn a_blocker_names_its_process_and_nothing_else() {
        let blocker = Blocker::running(Process::new(4242, b"claude"));
        assert_eq!(
            blocker.to_string(),
            "Claude Code resume could not be verified: \
             a process is using the workspace or the native session (pid 4242, claude)"
        );
        assert!(!Blocker::busy().to_string().contains("pid"));
    }

    #[test]
    fn lsof_output_groups_names_by_process() {
        let out = b"p101\0cbash\0\nfcwd\0n/ws/a\0\np202\0cclaude code\0\nfcwd\0n/elsewhere\0\n";
        let processes = lsof_processes(out);
        assert_eq!(
            processes,
            vec![
                (Process::new(101, b"bash"), vec![&b"/ws/a"[..]]),
                (Process::new(202, b"claude code"), vec![&b"/elsewhere"[..]]),
            ]
        );
        assert!(lsof_processes(b"").is_empty());
    }
}

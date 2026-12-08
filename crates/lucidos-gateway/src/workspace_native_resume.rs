//! Prove Claude Code can find the same transcript before publishing a new cwd.
//! The gateway never runs Claude Code, uses its credentials, or opens other profiles.
use super::{postgres, BoxError, GatewayState, Workspace};
#[cfg(target_os = "macos")]
use crate::cleanup_process::CleanupCommand;
use lucidos_home::claude_transcript::project_key;
use serde::{Deserialize, Serialize};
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

#[derive(Deserialize, Serialize)]
pub(super) struct Binding {
    pub(super) thread_id: String,
    pub(super) session_id: String,
    pub(super) title: Option<String>,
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
// can carry profile paths, session IDs or transcript contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Blocker {
    reason: &'static str,
    hard: bool,
}

impl Blocker {
    fn busy() -> Self {
        Self {
            reason: "a native session may still be running or cannot be checked",
            hard: true,
        }
    }
}

impl From<&'static str> for Blocker {
    fn from(reason: &'static str) -> Self {
        Self {
            reason,
            hard: false,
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
        )
    }
}

impl std::error::Error for Blocker {}

pub(super) fn preserve(rows: &[Binding], paths: &MovePaths<'_>) -> Result<(), BoxError> {
    for row in rows {
        preserve_binding(row, paths, true)?;
    }
    Ok(())
}

#[derive(Serialize)]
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
        cmd.args(["-S2", "-t"]);
        if cwd_only {
            cmd.args(["-a", "-d", "cwd"]);
        }
        let out = cmd
            .arg("--")
            .arg(path)
            .cleanup_output()
            .map_err(|_| Blocker::busy())?;
        if out.status.code() != Some(1) || !out.stdout.is_empty() || !out.stderr.is_empty() {
            return Err(Blocker::busy());
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn require_workspace_idle(workspace: &Path) -> Result<(), Blocker> {
    use std::os::unix::ffi::OsStrExt;
    let owner = unsafe { libc::geteuid() }.to_string();
    let out = Command::new(LSOF)
        .args(["-S2", "-a", "-u", &owner, "-d", "cwd", "-F0n"])
        .cleanup_output()
        .map_err(|_| Blocker::busy())?;
    if !out.status.success() || !out.stderr.is_empty() {
        return Err(Blocker::busy());
    }
    let matching = out.stdout.split(|&b| b == 0).any(|field| {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        field.strip_prefix(b"n").is_some_and(|path| {
            relative_to(Path::new(std::ffi::OsStr::from_bytes(path)), workspace).is_some()
        })
    });
    if matching {
        Err(Blocker::busy())
    } else {
        Ok(())
    }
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
    fn inode(path: &Path) -> io::Result<(u64, u64)> {
        let meta = fs::metadata(path)?;
        Ok((meta.dev(), meta.ino()))
    }
    // Processes and descriptors can close during the walk. A vanished entry
    // isn't a writer; a permission or IO error is no proof.
    fn live<T>(result: io::Result<T>) -> Result<Option<T>, Blocker> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Blocker::busy()),
        }
    }
    let cwd = cwd.canonicalize().map_err(|_| Blocker::busy())?;
    let transcript_inode = transcript
        .map(inode)
        .transpose()
        .map_err(|_| Blocker::busy())?;
    let owner = unsafe { libc::geteuid() };
    // No lsof package is needed on a minimal headless Linux installation.
    for process in fs::read_dir("/proc").map_err(|_| Blocker::busy())? {
        let process = process.map_err(|_| Blocker::busy())?;
        if process
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
            .is_none()
        {
            continue;
        }
        let dir = process.path();
        if !live(fs::metadata(&dir))?.is_some_and(|meta| meta.uid() == owner) {
            continue;
        }
        if live(fs::read_link(dir.join("cwd")))?.is_some_and(|path| path.starts_with(&cwd)) {
            return Err(Blocker::busy());
        }
        if let Some(transcript_inode) = transcript_inode {
            let Some(fds) = live(fs::read_dir(dir.join("fd")))? else {
                continue;
            };
            for fd in fds {
                let Some(fd) = live(fd)? else {
                    continue;
                };
                if live(inode(&fd.path()))? == Some(transcript_inode) {
                    return Err(Blocker::busy());
                }
            }
        }
    }
    Ok(())
}

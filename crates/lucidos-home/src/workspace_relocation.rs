use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

const RECORD_NAME: &str = "workspace-relocation";
pub const RECORD_LIMIT: u64 = 16 * 1024 * 1024;
const HEADER_LEN: usize = 2 * size_of::<u64>();
const FRESH_VERSION: &[u8] = b"fresh-v1";

#[derive(Debug, Eq)]
pub struct WorkspaceRelocation {
    target: PathBuf,
    recorded_source: PathBuf,
    source: PathBuf,
    // On-disk header keeps `(st_dev, st_ino)` for compatibility; cross-boot
    // checks match `st_ino` because macOS APFS reassigns `st_dev` on reboot.
    identity: (u64, u64),
    fresh_sessions: Vec<(String, String)>,
}

impl PartialEq for WorkspaceRelocation {
    fn eq(&self, other: &Self) -> bool {
        self.target == other.target
            && self.recorded_source == other.recorded_source
            && self.source == other.source
            && self.identity.1 == other.identity.1
            && self.fresh_sessions == other.fresh_sessions
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn is_absolute_path(path: &Path) -> bool {
    path.is_absolute()
        && path.parent().is_some()
        && !path.components().any(|c| c == Component::ParentDir)
}

fn identity(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn record_fields<'a>(
    paths: [&'a Path; 3],
    sessions: &'a [(String, String)],
) -> impl Iterator<Item = &'a [u8]> {
    paths
        .into_iter()
        .map(|path| path.as_os_str().as_bytes())
        .chain((!sessions.is_empty()).then_some(FRESH_VERSION))
        .chain(
            sessions
                .iter()
                .flat_map(|(thread, session)| [thread.as_bytes(), session.as_bytes()]),
        )
}

impl WorkspaceRelocation {
    pub fn for_move(
        target: &Path,
        recorded_source: &Path,
        source: &Path,
        moved_identity: (u64, u64),
    ) -> io::Result<Self> {
        let record = Self {
            target: target.to_owned(),
            recorded_source: recorded_source.to_owned(),
            source: source.to_owned(),
            identity: moved_identity,
            fresh_sessions: Vec::new(),
        };
        record.verify(target)?;
        Ok(record)
    }

    pub fn with_fresh_sessions(mut self, sessions: Vec<(String, String)>) -> io::Result<Self> {
        Self::check_fresh_sessions(&self.target, &self.recorded_source, &self.source, &sessions)?;
        self.fresh_sessions = sessions;
        Ok(self)
    }

    pub fn check_fresh_sessions(
        target: &Path,
        recorded_source: &Path,
        source: &Path,
        sessions: &[(String, String)],
    ) -> io::Result<()> {
        if sessions.iter().any(|(thread, session)| {
            thread.is_empty()
                || session.is_empty()
                || thread.contains('\0')
                || session.contains('\0')
        }) {
            return Err(invalid("invalid fresh-session relocation evidence"));
        }
        let len = HEADER_LEN
            + record_fields([target, recorded_source, source], sessions)
                .map(|field| field.len() + 1)
                .sum::<usize>();
        if len as u64 > RECORD_LIMIT {
            return Err(invalid("too many Claude Code sessions to record as fresh"));
        }
        Ok(())
    }

    pub fn affected_thread(&self, thread: &str) -> bool {
        self.fresh_sessions.iter().any(|(t, _)| t == thread)
    }

    pub fn starts_fresh(&self, thread: &str, session: &str) -> bool {
        self.fresh_sessions
            .iter()
            .any(|(t, s)| t == thread && s == session)
    }

    fn verify(&self, workspace: &Path) -> io::Result<Metadata> {
        if [&self.source, &self.recorded_source, &self.target]
            .into_iter()
            .any(|p| !is_absolute_path(p))
            || self.target.starts_with(&self.source)
            || self.target.starts_with(&self.recorded_source)
            || self.source.starts_with(&self.target)
            || self.recorded_source.starts_with(&self.target)
            || self.source.file_name() != self.recorded_source.file_name()
        {
            return Err(invalid("invalid workspace relocation roots"));
        }
        let target = workspace.canonicalize()?;
        let meta = fs::symlink_metadata(workspace)?;
        let runtime = fs::symlink_metadata(workspace.join(crate::HOME_DIR_NAME))?;
        if target != self.target
            || !meta.is_dir()
            || meta.ino() != self.identity.1
            || !runtime.is_dir()
            || runtime.uid() != meta.uid()
        {
            return Err(invalid(
                "workspace relocation directory identity does not match",
            ));
        }
        Ok(meta)
    }

    pub fn target(&self) -> &Path {
        &self.target
    }

    pub fn source(&self) -> &Path {
        &self.source
    }

    pub fn record_path(&self) -> PathBuf {
        Self::record_path_in(&self.target)
    }

    pub fn record_path_in(workspace: &Path) -> PathBuf {
        workspace.join(crate::HOME_DIR_NAME).join(RECORD_NAME)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(self.identity.0.to_le_bytes());
        bytes.extend(self.identity.1.to_le_bytes());
        for field in record_fields(
            [&self.target, &self.recorded_source, &self.source],
            &self.fresh_sessions,
        ) {
            bytes.extend(field);
            bytes.push(0);
        }
        bytes
    }

    pub fn load(workspace: &Path) -> io::Result<Option<Self>> {
        let path = Self::record_path_in(workspace);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if !meta.is_file() || meta.mode() & 0o777 != 0o600 || meta.len() > RECORD_LIMIT {
            return Err(invalid("invalid workspace relocation record file"));
        }
        let file = File::open(path)?;
        if identity(&file.metadata()?) != identity(&meta) {
            return Err(invalid("workspace relocation record changed while opening"));
        }
        let mut header = [0; HEADER_LEN];
        let mut bytes = Vec::new();
        let mut file = file.take(RECORD_LIMIT + 1);
        file.read_exact(&mut header)?;
        file.read_to_end(&mut bytes)?;
        if bytes.len() + header.len() > RECORD_LIMIT as usize {
            return Err(invalid("workspace relocation record is too large"));
        }
        let bad_format = || invalid("invalid workspace relocation record format");
        let mut fields = bytes
            .strip_suffix(&[0])
            .ok_or_else(bad_format)?
            .split(|&b| b == 0);
        let target = fields.next().ok_or_else(bad_format)?;
        let recorded_source = fields.next().ok_or_else(bad_format)?;
        let source = fields.next().ok_or_else(bad_format)?;
        let mut sessions = Vec::new();
        if let Some(version) = fields.next() {
            if version != FRESH_VERSION {
                return Err(bad_format());
            }
            let owned = |bytes: &[u8]| {
                std::str::from_utf8(bytes)
                    .ok()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("invalid fresh-session relocation evidence"))
            };
            while let Some(thread) = fields.next() {
                let session = fields.next().ok_or_else(bad_format)?;
                sessions.push((owned(thread)?, owned(session)?));
            }
            if sessions.is_empty() {
                return Err(bad_format());
            }
        }
        let path = |bytes| PathBuf::from(OsStr::from_bytes(bytes));
        let record = Self {
            target: path(target),
            recorded_source: path(recorded_source),
            source: path(source),
            identity: (
                u64::from_le_bytes(header[..8].try_into().expect("device bytes")),
                u64::from_le_bytes(header[8..].try_into().expect("inode bytes")),
            ),
            fresh_sessions: Vec::new(),
        }
        .with_fresh_sessions(sessions)?;
        if record.verify(workspace)?.uid() != meta.uid() {
            return Err(invalid("workspace relocation record owner does not match"));
        }
        Ok(Some(record))
    }

    /// INVARIANT: Never consult the old location. It may already belong to a different workspace.
    pub fn rebase(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        let Some(suffix) = [&self.recorded_source, &self.source]
            .iter()
            .find_map(|root| path.strip_prefix(root).ok())
        else {
            return Ok(None);
        };
        if suffix
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(invalid("unsafe relative path in relocated workspace"));
        }
        let meta = fs::symlink_metadata(&self.target)?;
        if !meta.is_dir() || meta.ino() != self.identity.1 {
            return Err(invalid("relocated workspace directory changed"));
        }
        let candidate = self.target.join(suffix);
        // INVARIANT: Missing worktrees may be recreated, but only inside this workspace.
        for ancestor in candidate.ancestors() {
            match fs::symlink_metadata(ancestor) {
                Ok(_) => {
                    let physical = ancestor.canonicalize()?;
                    if !physical.starts_with(&self.target) {
                        return Err(invalid("path leaves relocated workspace"));
                    }
                    if ancestor == candidate {
                        return Ok(Some(physical));
                    }
                    let missing = candidate
                        .strip_prefix(ancestor)
                        .expect("candidate ancestor");
                    return Ok(Some(physical.join(missing)));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && ancestor != self.target => {}
                Err(e) => return Err(e),
            }
        }
        unreachable!("the target is an ancestor of the candidate")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn relocation_round_trips_thousands_of_fresh_sessions() {
        let fixture = tempfile::tempdir().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let old = parent.join("legacy/notes");
        let new = parent.join("workspaces/notes");
        fs::create_dir_all(new.join(crate::HOME_DIR_NAME)).unwrap();
        let id = identity(&fs::metadata(&new).unwrap());
        let sessions = (0..5_000)
            .map(|n| {
                (
                    format!("00000000-0000-4000-8000-{n:012x}"),
                    "10000000-0000-4000-8000-000000000000".to_owned(),
                )
            })
            .collect();
        let record = WorkspaceRelocation::for_move(&new, &old, &old, id)
            .unwrap()
            .with_fresh_sessions(sessions)
            .unwrap();
        fs::write(record.record_path(), record.encode()).unwrap();
        fs::set_permissions(record.record_path(), fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(WorkspaceRelocation::load(&new).unwrap(), Some(record));
    }

    #[test]
    fn relocation_matches_only_recorded_roots_and_the_moved_inode() {
        let fixture = tempfile::tempdir().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let old = parent.join("private/workspaces/notes");
        let alias = parent.join("alias/workspaces/notes");
        let new = parent.join("workspaces/notes-2");
        fs::create_dir_all(new.join(crate::HOME_DIR_NAME)).unwrap();
        let id = identity(&fs::metadata(&new).unwrap());
        let record = WorkspaceRelocation::for_move(&new, &alias, &old, id).unwrap();
        fs::write(record.record_path(), record.encode()).unwrap();
        fs::set_permissions(record.record_path(), fs::Permissions::from_mode(0o600)).unwrap();
        let loaded = WorkspaceRelocation::load(&new).unwrap().unwrap();
        for source in [&old, &alias] {
            assert_eq!(
                loaded.rebase(&source.join("repo")).unwrap(),
                Some(new.join("repo"))
            );
            assert!(loaded.rebase(&source.join("../another/repo")).is_err());
        }
        assert_eq!(
            loaded.rebase(&parent.join("unrelated/notes/repo")).unwrap(),
            None
        );
        symlink(&parent, new.join("escape")).unwrap();
        assert!(loaded.rebase(&old.join("escape/not-there")).is_err());
        symlink(parent.join("absent"), new.join("dangling")).unwrap();
        assert!(loaded.rebase(&old.join("dangling/repo")).is_err());
        let elsewhere = parent.join("copied");
        fs::rename(&new, &elsewhere).unwrap();
        fs::create_dir_all(new.join(crate::HOME_DIR_NAME)).unwrap();
        fs::copy(
            WorkspaceRelocation::record_path_in(&elsewhere),
            record.record_path(),
        )
        .unwrap();
        assert!(WorkspaceRelocation::load(&new).is_err());
    }

    #[test]
    fn relocation_survives_device_id_change_after_reboot() {
        let fixture = tempfile::tempdir().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let old = parent.join("legacy/notes");
        let new = parent.join("workspaces/notes");
        fs::create_dir_all(new.join(crate::HOME_DIR_NAME)).unwrap();
        let id = identity(&fs::metadata(&new).unwrap());
        let record = WorkspaceRelocation::for_move(&new, &old, &old, id).unwrap();
        let mut encoded = record.encode();
        let shifted_dev = id.0.wrapping_add(5);
        encoded[..8].copy_from_slice(&shifted_dev.to_le_bytes());
        fs::write(record.record_path(), &encoded).unwrap();
        fs::set_permissions(record.record_path(), fs::Permissions::from_mode(0o600)).unwrap();

        let loaded = WorkspaceRelocation::load(&new).unwrap().unwrap();
        assert_eq!(loaded, record);
        assert_eq!(
            loaded.rebase(&old.join("repo")).unwrap(),
            Some(new.join("repo"))
        );

        let wrong_ino = id.1.wrapping_add(1);
        encoded[8..16].copy_from_slice(&wrong_ino.to_le_bytes());
        fs::write(record.record_path(), &encoded).unwrap();
        assert!(WorkspaceRelocation::load(&new).is_err());
    }
}

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, Serialize, Deserialize)]
pub struct TriggerFolderGrant {
    pub folder: PathBuf,
    // Keep `device` for legacy grants and mounts without a persistent volume ID.
    device: u64,
    inode: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume_id: Option<String>,
}

impl PartialEq for TriggerFolderGrant {
    fn eq(&self, other: &Self) -> bool {
        if self.folder != other.folder || self.inode != other.inode {
            return false;
        }
        match (&self.volume_id, &other.volume_id) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.device == other.device,
            _ => false,
        }
    }
}

impl TriggerFolderGrant {
    pub fn inspect(folder: &Path, workspace: &Path) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let folder = folder.canonicalize().ok()?;
            let workspace = workspace.canonicalize().ok()?;
            if folder.starts_with(&workspace) || workspace.starts_with(&folder) {
                return None;
            }
            let policy = super::agent_sandbox::policy_for(&workspace).resolved();
            if policy.hides_resolved(&folder)
                || policy
                    .private
                    .iter()
                    .chain(&policy.hidden)
                    .chain(&policy.read_only)
                    .any(|root| root.starts_with(&folder) || folder.starts_with(root))
            {
                return None;
            }
            let meta = folder.metadata().ok()?;
            meta.is_dir().then(|| Self {
                volume_id: volume_id(&folder),
                folder,
                device: meta.dev(),
                inode: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (folder, workspace);
            None
        }
    }

    /// Check whether this persisted or card-recorded grant still matches `live`.
    ///
    /// When both sides carry a persistent `volume_id`, `device` is ignored so the
    /// grant survives reboot `st_dev` renumbering while rejecting swapped volumes.
    /// A legacy grant without `volume_id` still matches a live folder on the same
    /// `(device, inode)` so upgrades never invalidate existing grants.
    pub fn matches_live(&self, live: &Self) -> bool {
        if self.folder != live.folder || self.inode != live.inode {
            return false;
        }
        match (&self.volume_id, &live.volume_id) {
            (Some(a), Some(b)) => a == b,
            (None, _) => self.device == live.device,
            (Some(_), None) => false,
        }
    }

    pub fn has_volume_id(&self) -> bool {
        self.volume_id.is_some()
    }

    pub fn would_downgrade(&self, held: &[Self]) -> bool {
        !self.has_volume_id()
            && held
                .iter()
                .any(|existing| existing.folder == self.folder && existing.has_volume_id())
    }

    pub fn still_valid(&self, workspace: &Path) -> bool {
        Self::inspect(&self.folder, workspace).is_some_and(|live| self.matches_live(&live))
    }
}

#[cfg(target_os = "macos")]
fn volume_id(path: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut sfs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `statfs` reads a NUL-terminated path and fills `sfs` on success.
    if unsafe { libc::statfs(c_path.as_ptr(), sfs.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: zero return guarantees `sfs` holds a NUL-terminated `f_mntonname`.
    let sfs = unsafe { sfs.assume_init() };
    #[repr(C)]
    struct VolUuid {
        length: u32,
        returned: libc::attribute_set_t,
        uuid: [u8; 16],
    }
    let mut list = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buf = std::mem::MaybeUninit::<VolUuid>::zeroed();
    // SAFETY: `f_mntonname` is NUL-terminated and `buf` matches the requested attributes.
    let rc = unsafe {
        libc::getattrlist(
            sfs.f_mntonname.as_ptr(),
            (&mut list as *mut libc::attrlist).cast(),
            buf.as_mut_ptr().cast(),
            std::mem::size_of::<VolUuid>(),
            0,
        )
    };
    // SAFETY: `buf` was zeroed and filled by `getattrlist` on zero return.
    let buf = (rc == 0).then(|| unsafe { buf.assume_init() })?;
    let has_uuid = (buf.length as usize) >= std::mem::size_of::<VolUuid>()
        && (buf.returned.volattr & libc::ATTR_VOL_UUID) != 0
        && buf.uuid != [0u8; 16];
    has_uuid.then(|| uuid::Uuid::from_bytes(buf.uuid).to_string())
}

#[cfg(target_os = "linux")]
fn volume_id(path: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut vfs = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `statvfs` reads a NUL-terminated path and fills `vfs` on success.
    if unsafe { libc::statvfs(c_path.as_ptr(), vfs.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: zero return guarantees `vfs` is initialized.
    let fsid = unsafe { vfs.assume_init() }.f_fsid;
    (fsid != 0).then(|| format!("fsid:{fsid:016x}"))
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn volume_id(_path: &Path) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Outside {
        _temp: tempfile::TempDir,
        workspace: PathBuf,
        folder: PathBuf,
        sandbox: crate::core::agent_sandbox::Sandbox,
    }

    fn outside() -> Outside {
        let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let workspace = temp.path().join("workspace");
        let folder = temp.path().join("outside");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&folder).unwrap();
        let sandbox =
            crate::core::agent_sandbox::Sandbox::enforced_for_test(lucidos_agent_sandbox::Policy {
                write_scope: Some(vec![workspace.canonicalize().unwrap()]),
                ..Default::default()
            });
        Outside {
            _temp: temp,
            workspace,
            folder: folder.canonicalize().unwrap(),
            sandbox,
        }
    }

    fn refused(outside: &Outside, path: &Path) -> Option<TriggerFolderGrant> {
        let diagnostic = format!("sh: {}: Permission denied", path.display());
        folder_refusal(&outside.sandbox, &outside.workspace, &diagnostic)
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn an_incidental_refusal_never_shadows_a_grantable_folder() {
        let outside = outside();
        let diagnostic = format!(
            "sh: {}: Operation not permitted\nSandbox refused a write to /dev/dtracehelper",
            outside.folder.join("cue.mp3").display()
        );
        let grant = folder_refusal(&outside.sandbox, &outside.workspace, &diagnostic).unwrap();
        assert_eq!(grant.folder, outside.folder);
    }

    #[test]
    fn a_folder_the_engine_can_write_gets_a_card() {
        let outside = outside();
        let grant = refused(&outside, &outside.folder.join("new")).unwrap();
        assert_eq!(grant.folder, outside.folder);
        let existing = outside.folder.join("existing");
        std::fs::write(&existing, "keep").unwrap();
        assert_eq!(refused(&outside, &existing), Some(grant));
        assert_eq!(refused(&outside, &outside.workspace.join("new")), None);
    }

    #[cfg(unix)]
    #[test]
    fn refusals_the_engine_shares_get_no_card() {
        // SAFETY: `geteuid` reads the caller's id and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let outside = outside();
        let read_only_file = outside.folder.join("read-only");
        std::fs::write(&read_only_file, "keep").unwrap();
        set_mode(&read_only_file, 0o444);
        assert_eq!(refused(&outside, &read_only_file), None);

        let unreadable = outside.folder.join("unreadable");
        std::fs::write(&unreadable, "keep").unwrap();
        set_mode(&unreadable, 0o200);
        assert_eq!(refused(&outside, &unreadable), None);

        let locked = outside.folder.join("locked");
        std::fs::create_dir(&locked).unwrap();
        set_mode(&locked, 0o555);
        assert_eq!(refused(&outside, &locked.join("new")), None);
        set_mode(&locked, 0o755);
    }
}

/// The newest refused write in `diagnostic` that a folder grant could allow.
/// A refusal of an incidental path, such as a hidden one, never shadows it.
pub fn folder_refusal(
    sandbox: &super::agent_sandbox::Sandbox,
    workspace: &Path,
    diagnostic: &str,
) -> Option<TriggerFolderGrant> {
    if !sandbox.has_trigger_write_scope() {
        return None;
    }
    let policy = sandbox.policy_for_execution(workspace).resolved();
    let roots = policy.write_scope.as_ref()?;
    diagnostic
        .lines()
        .rev()
        .filter_map(lucidos_home::write_refusal::refused_path)
        .find_map(|path| grantable_folder(&policy, roots, workspace, path))
}

fn grantable_folder(
    policy: &lucidos_agent_sandbox::Policy,
    roots: &[std::path::PathBuf],
    workspace: &Path,
    path: &Path,
) -> Option<TriggerFolderGrant> {
    if policy.hides_resolved(path) {
        return None;
    }
    let existing = path
        .ancestors()
        .find_map(|ancestor| ancestor.canonicalize().ok())?;
    let folder = if existing.is_dir() {
        existing.as_path()
    } else {
        existing.parent()?
    };
    if roots.iter().any(|root| folder.starts_with(root)) {
        return None;
    }
    let engine_may_write =
        engine_can_write(folder) && (existing.is_dir() || engine_can_write(&existing));
    if !engine_may_write {
        return None;
    }
    TriggerFolderGrant::inspect(folder, workspace)
}

fn engine_can_write(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(meta) = path.metadata() else {
            return false;
        };
        let (opens, mode) = if meta.is_dir() {
            (std::fs::read_dir(path).is_ok(), libc::W_OK | libc::X_OK)
        } else if meta.is_file() {
            (std::fs::File::open(path).is_ok(), libc::W_OK)
        } else {
            return false;
        };
        opens
            && std::ffi::CString::new(path.as_os_str().as_bytes())
                // SAFETY: `access` reads a NUL-terminated path and keeps no pointer.
                .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), mode) } == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

#[derive(Debug)]
pub struct ScriptFolderRefusal {
    pub grant: TriggerFolderGrant,
    pub output: String,
}

impl std::fmt::Display for ScriptFolderRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}\n\n{}",
            self.output,
            folder_refusal_reason(&self.grant)
        )
    }
}

pub fn script_failure(
    sandbox: &super::agent_sandbox::Sandbox,
    workspace: &Path,
    output: String,
) -> Box<dyn std::error::Error + Send + Sync> {
    match folder_refusal(sandbox, workspace, &output) {
        Some(grant) => Box::new(ScriptFolderRefusal { grant, output }),
        None => output.into(),
    }
}

pub fn folder_refusal_reason(grant: &TriggerFolderGrant) -> String {
    format!(
        "The trigger was refused a write in {}.",
        grant.folder.display()
    )
}

impl std::error::Error for ScriptFolderRefusal {}

pub fn script_refusal_thread_events(
    message: String,
    title: String,
    reason: &str,
) -> Vec<(
    crate::engine::thread_events::ThreadEvent,
    crate::engine::thread_events::EventMeta,
)> {
    use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, ThreadEvent};

    let request_event_id = uuid::Uuid::new_v4();
    let meta = EventMeta {
        channel: Some(EventChannel::Trigger),
        ..EventMeta::NONE
    };
    vec![
        (
            ThreadEvent::MessageReceived {
                text: message,
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                wake_mode: None,
                mode: ActorMode::Engine,
                model: None,
                reasoning_effort: None,
                provider: None,
                origin: None,
                reaction_event_id: None,
                voice_session_id: None,
            },
            EventMeta {
                event_id: Some(request_event_id),
                ..meta.clone()
            },
        ),
        (ThreadEvent::ThreadTitleRenamed { title }, meta.clone()),
        (
            ThreadEvent::ResponseFailed {
                error: reason.into(),
                spend_cap: None,
                agent_exit: None,
                provider_error: None,
            },
            EventMeta {
                request_event_id: Some(request_event_id),
                ..meta
            },
        ),
    ]
}

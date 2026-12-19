use std::env;
use std::ffi::CString;
use std::fs::{self, DirBuilder, File, Metadata, TryLockError};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt};
use std::path::{Component, Path};

use crate::workspace::BoxError;

const PROFILE: &str = ".claude";
const STATE_DIR: &str = ".claude-state";
const NESTED_PROFILE: &str = "profile";

pub(crate) fn migrate() -> Result<(), BoxError> {
    let home = env::var_os("HOME").ok_or("HOME must name the Linux engine user's home")?;
    let home = Path::new(&home);
    if !home.is_absolute() {
        return Err("HOME must be an absolute path".into());
    }
    let home_dir = File::open(home)?;
    // SAFETY: geteuid has no arguments or side effects.
    let uid = unsafe { libc::geteuid() };
    require_owned_directory(&home_dir.metadata()?, uid, "HOME")?;
    match home_dir.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err("A profile migration is already running".into());
        }
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }

    let profile = home.join(PROFILE);
    let state = home.join(STATE_DIR);
    let nested = state.join(NESTED_PROFILE);
    let relative_target = Path::new(STATE_DIR).join(NESTED_PROFILE);
    let metadata = fs::symlink_metadata(&profile)
        .map_err(|error| format!("Cannot inspect ~/.claude: {error}"))?;

    if metadata.is_symlink() {
        if fs::read_link(&profile)? != relative_target {
            return Err("~/.claude points to a different profile".into());
        }
        let state_dir = open_state_directory(&state, uid)?;
        require_owned_directory(
            &fs::symlink_metadata(&nested)?,
            uid,
            "~/.claude-state/profile",
        )?;
        state_dir.sync_all()?;
        home_dir.sync_all()?;
        println!("Claude Code's default profile is already migrated.");
        return Ok(());
    }

    require_owned_directory(&metadata, uid, "~/.claude")?;
    check_links(&profile.canonicalize()?, &profile, 0)?;
    match DirBuilder::new().mode(0o700).create(&state) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("Cannot create ~/.claude-state: {error}").into()),
    }
    let state_dir = open_state_directory(&state, uid)?;
    for entry in fs::read_dir(&state)? {
        let entry = entry?;
        if entry.file_name() != NESTED_PROFILE
            || !entry.file_type()?.is_symlink()
            || fs::read_link(entry.path())? != relative_target
        {
            return Err("~/.claude-state contains an unexpected entry".into());
        }
    }

    // INVARIANT: Until the exchange, ~/.claude is the original directory.
    // The staged link has its final target text and can be reused after interruption.
    match symlink(&relative_target, &nested) {
        Ok(()) => {}
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && fs::read_link(&nested)? == relative_target => {}
        Err(error) => return Err(error.into()),
    }
    state_dir.sync_all()?;
    home_dir.sync_all()?;

    let profile_name = CString::new(PROFILE)?;
    let nested_name = CString::new(NESTED_PROFILE)?;
    // SAFETY: Both descriptors are open and both names are nul-terminated.
    let result = unsafe {
        libc::renameat2(
            home_dir.as_raw_fd(),
            profile_name.as_ptr(),
            state_dir.as_raw_fd(),
            nested_name.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if result != 0 {
        return Err(format!(
            "Cannot exchange the Claude profile and its staged link: {}",
            io::Error::last_os_error()
        )
        .into());
    }

    state_dir.sync_all()?;
    home_dir.sync_all()?;
    if !fs::metadata(&profile).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(
            "The profile moved, but ~/.claude no longer opens it. Check ~/.claude-state.".into(),
        );
    }
    println!("Migrated Claude Code's default profile. ~/.claude still opens it.");
    Ok(())
}

fn open_state_directory(state: &Path, uid: u32) -> Result<File, BoxError> {
    let metadata = fs::symlink_metadata(state)?;
    require_owned_directory(&metadata, uid, "~/.claude-state")?;
    if metadata.mode() & 0o777 != 0o700 {
        return Err("~/.claude-state must have mode 0700".into());
    }
    Ok(File::open(state)?)
}

fn require_owned_directory(metadata: &Metadata, uid: u32, name: &str) -> Result<(), BoxError> {
    if !metadata.is_dir() || metadata.uid() != uid {
        return Err(format!("{name} must be a directory owned by the current user").into());
    }
    Ok(())
}

fn check_links(dir: &Path, profile: &Path, depth: usize) -> Result<(), BoxError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            check_links(&path, profile, depth + 1)?;
        } else if kind.is_symlink() {
            let target = fs::read_link(&path)?;
            if target.is_absolute() {
                // INVARIANT: After the exchange, a parent step below ~/.claude
                // resolves inside ~/.claude-state instead of HOME.
                if target.starts_with(profile)
                    && target.components().any(|step| step == Component::ParentDir)
                {
                    return Err(
                        "~/.claude contains a symlink whose target leaves ~/.claude through a parent step"
                            .into(),
                    );
                }
                continue;
            }
            // INVARIANT: A relative target must stay inside the moved tree.
            // After a normal component, a parent step could traverse another link.
            let mut steps = target.components().peekable();
            let mut parents = 0;
            while let Some(step @ (Component::CurDir | Component::ParentDir)) = steps.peek() {
                parents += usize::from(*step == Component::ParentDir);
                steps.next();
            }
            if parents > depth || steps.any(|step| step == Component::ParentDir) {
                return Err(
                    "~/.claude contains a relative symlink whose target may change after migration"
                        .into(),
                );
            }
        }
    }
    Ok(())
}

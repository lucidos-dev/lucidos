use lucidos_core::libc;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const CONFIG: &str = ".claude.json";

fn held(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(
            "Expected a regular Claude Code settings file",
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn publish(dir: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|error| error.error)?;
    File::open(dir)?.sync_all()
}

fn has_private_ancestor(home: &Path, resolved: &Path, owner: u32) -> io::Result<bool> {
    if !resolved.starts_with(home) {
        return Ok(false);
    }
    let mut dir = resolved.parent();
    while let Some(ancestor) = dir {
        if !ancestor.starts_with(home) {
            break;
        }
        let meta = std::fs::symlink_metadata(ancestor)?;
        if meta.is_dir() && meta.uid() == owner && meta.mode() & 0o077 == 0 {
            return Ok(true);
        }
        if ancestor == home {
            break;
        }
        dir = ancestor.parent();
    }
    Ok(false)
}

pub(super) fn adopt(home: &Path, state: &File, minimum: bool) -> io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let logical = home.join(".claude");
    if !home.is_absolute() || lucidos_agent_sandbox::temp_dirs::is_shared(&logical) {
        return Err(io::Error::other(
            "Claude Code needs a private home outside shared temporary storage",
        ));
    }
    let open = |path: &Path| {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    };
    let home_fd = open(&home.canonicalize()?)?;
    let entry = held(&home_fd).join(".claude");
    match std::fs::DirBuilder::new().mode(0o700).create(&entry) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let resolved = entry.canonicalize()?;
    let profile = open(&resolved)?;
    let meta = profile.metadata()?;
    let identity = (meta.dev(), meta.ino());
    let validate = || -> io::Result<()> {
        let current = logical.metadata()?;
        let owner = state.metadata()?.uid();
        let home_canonical = held(&home_fd).canonicalize()?;
        let private_ancestor = has_private_ancestor(&home_canonical, &resolved, owner)?;
        if current.mode() & 0o002 != 0 || (current.mode() & 0o020 != 0 && !private_ancestor) {
            return Err(io::Error::other(format!("Claude Code profile {} is writable by other users or groups. Remove group and other write permissions from that directory and retry.", resolved.display())));
        }
        if identity != (current.dev(), current.ino())
            || logical.canonicalize()? != resolved
            || current.uid() != owner
            || resolved.starts_with(held(state).canonicalize()?)
            || home.canonicalize()?.starts_with(&resolved)
            || lucidos_agent_sandbox::temp_dirs::is_shared(&resolved)
        {
            return Err(io::Error::other(
                "Unsafe or changed Claude Code profile directory",
            ));
        }
        Ok(())
    };
    // The directory survives atomic settings saves and the profile exchange in ADR 0848.
    profile.lock()?;
    validate()?;
    let records = held(state);
    let record = records.join(format!("claude-{}-{}", identity.0, identity.1));
    let adopted = match read(&record)?.as_deref() {
        Some(b"adopted") => true,
        None => false,
        _ => return Err(io::Error::other("Invalid Claude Code profile record")),
    };
    let dir = held(&profile);
    let config = dir.join(CONFIG);
    let current = read(&config)?;
    if current.is_none() || (minimum && !adopted) {
        if let Some(old) = read(&held(&home_fd).join(CONFIG))? {
            match current {
                None => publish(&dir, &config, &old)?,
                Some(bytes) if bytes != old => return Err(io::Error::other(format!(
                    "Claude Code settings differ: {} and {}. Reconcile both files and continue, or set CLAUDE_CONFIG_DIR for a new thread.",
                    home.join(CONFIG).display(), logical.join(CONFIG).display()))),
                Some(_) => (),
            }
        }
    }
    validate()?;
    if !adopted {
        publish(&records, &record, b"adopted")?;
    }
    Ok(logical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn fixture() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap()
    }

    #[test]
    fn group_writable_profile_requires_a_private_home() {
        use std::os::unix::fs::PermissionsExt;
        let home = fixture();
        let records = fixture();
        let state = File::open(records.path()).unwrap();
        let dir = home.path().join(".claude");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o775)).unwrap();
        adopt(home.path(), &state, false).unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(adopt(home.path(), &state, true)
            .unwrap_err()
            .to_string()
            .contains("Remove group"));
    }

    #[test]
    fn group_writable_migrated_profile_accepts_private_state_parent() {
        use std::os::unix::fs::PermissionsExt;
        let home = fixture();
        let records = fixture();
        let state = File::open(records.path()).unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let state_dir = home.path().join(".claude-state");
        fs::create_dir(&state_dir).unwrap();
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).unwrap();
        let moved = state_dir.join("profile");
        fs::create_dir(&moved).unwrap();
        fs::set_permissions(&moved, fs::Permissions::from_mode(0o775)).unwrap();
        let logical = home.path().join(".claude");
        symlink(".claude-state/profile", &logical).unwrap();

        assert_eq!(adopt(home.path(), &state, true).unwrap(), logical);

        // World-writable profiles are still rejected even under a 0700 parent.
        fs::set_permissions(&moved, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(adopt(home.path(), &state, true)
            .unwrap_err()
            .to_string()
            .contains("Remove group"));

        // Loosening the state parent rejects a group-writable profile when HOME is also non-private.
        fs::set_permissions(&moved, fs::Permissions::from_mode(0o775)).unwrap();
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(adopt(home.path(), &state, true)
            .unwrap_err()
            .to_string()
            .contains("Remove group"));
    }

    #[test]
    fn adoption_survives_atomic_saves_profile_migration_and_opt_out() {
        let home = fixture();
        let records = fixture();
        let state = File::open(records.path()).unwrap();
        let dir = home.path().join(".claude");
        let legacy = home.path().join(CONFIG);
        fs::write(&legacy, "first").unwrap();
        adopt(home.path(), &state, false).unwrap();
        assert_eq!(fs::read_to_string(dir.join(CONFIG)).unwrap(), "first");
        fs::write(dir.join("saved"), "updated").unwrap();
        fs::rename(dir.join("saved"), dir.join(CONFIG)).unwrap();
        let moved = home.path().join(".claude-state/profile");
        fs::create_dir(moved.parent().unwrap()).unwrap();
        fs::rename(&dir, &moved).unwrap();
        symlink(&moved, &dir).unwrap();
        assert_eq!(adopt(home.path(), &state, true).unwrap(), dir);
        assert_eq!(fs::read_to_string(dir.join(CONFIG)).unwrap(), "updated");
        assert_eq!(fs::read_to_string(legacy).unwrap(), "first");
        fs::remove_file(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(CONFIG), "other").unwrap();
        assert!(adopt(home.path(), &state, true)
            .unwrap_err()
            .to_string()
            .contains("Claude Code settings differ"));
        adopt(home.path(), &state, false).unwrap();
        assert_eq!(fs::read_to_string(dir.join(CONFIG)).unwrap(), "other");
    }

    #[test]
    fn concurrent_first_use_and_unsafe_config_links() {
        let home = fixture();
        let records = fixture();
        let state = File::open(records.path()).unwrap();
        std::fs::write(home.path().join(CONFIG), "original").unwrap();
        std::thread::scope(|threads| {
            for _ in 0..4 {
                threads.spawn(|| adopt(home.path(), &state, true).unwrap());
            }
        });
        let config = home.path().join(".claude").join(CONFIG);
        assert_eq!(fs::read_to_string(&config).unwrap(), "original");
        fs::remove_file(&config).unwrap();
        symlink(home.path().join(CONFIG), config).unwrap();
        assert!(adopt(home.path(), &state, true).is_err());
    }
}

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const LIFETIME: std::time::Duration = std::time::Duration::from_secs(900);
pub const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

const RELEASED: &str = "released";
const RESUMED: &str = "resumed";
const GATEWAY_CLAIMED: &str = "gateway-claimed";

/// How a disposable gateway takes its scope: fresh storage, or storage its
/// previous supervisor released after a verified stop (ADR 0702 amendment).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    Fresh,
    Resume,
}

impl Claim {
    pub const ALL: [Self; 2] = [Self::Fresh, Self::Resume];

    pub fn gateway_flag(self) -> &'static str {
        match self {
            Self::Fresh => "--disposable",
            Self::Resume => "--disposable-resume",
        }
    }

    pub fn service_flag(self) -> &'static str {
        match self {
            Self::Fresh => "--disposable-service",
            Self::Resume => "--disposable-resume",
        }
    }

    pub fn supervisor_flag(self) -> &'static str {
        match self {
            Self::Fresh => "--disposable-supervisor",
            Self::Resume => "--disposable-resume-supervisor",
        }
    }
}

fn is_plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

#[derive(Clone, Debug)]
pub struct Scope {
    root: PathBuf,
}

impl Scope {
    pub fn create(root: &Path) -> io::Result<Self> {
        if !root.is_absolute() {
            return Err(io::Error::other("disposable root must be absolute"));
        }
        crate::create_new_storage_root(root)?;
        let scope = Self {
            root: root.canonicalize()?,
        };
        for dir in scope.storage_dirs() {
            crate::create_new_storage_root(&dir)?;
        }
        std::fs::write(scope.root.join("scope"), "disposable-v1\n")?;
        Ok(scope)
    }

    pub fn open(root: &Path) -> io::Result<Self> {
        let scope = Self {
            root: root.canonicalize()?,
        };
        if std::fs::read_to_string(scope.root.join("scope"))? != "disposable-v1\n" {
            return Err(io::Error::other("invalid disposable scope"));
        }
        scope.validate_storage()?;
        Ok(scope)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }
    pub fn app_data(&self) -> PathBuf {
        self.root.join(crate::GATEWAY_DIR_NAME)
    }
    pub fn private_dir(&self) -> PathBuf {
        self.root.join("private")
    }

    pub fn workspaces(&self) -> PathBuf {
        crate::workspaces_dir_in(&self.root)
    }

    fn storage_dirs(&self) -> [PathBuf; 4] {
        [
            self.home(),
            self.app_data(),
            self.private_dir(),
            self.workspaces(),
        ]
    }

    fn validate_storage(&self) -> io::Result<()> {
        for path in self.storage_dirs() {
            if path.canonicalize()? != path || !path.is_dir() {
                return Err(io::Error::other(
                    "disposable storage must not contain symlinks",
                ));
            }
        }
        Ok(())
    }

    fn require_fresh_storage(&self) -> io::Result<()> {
        self.validate_storage()?;
        for path in self.storage_dirs() {
            if std::fs::read_dir(path)?.next().is_some() {
                return Err(io::Error::other("disposable storage must be fresh"));
            }
        }
        Ok(())
    }

    pub fn claim_supervisor(&self) -> io::Result<()> {
        use std::io::Write;
        self.require_fresh_storage()?;
        let mut marker = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.root.join("supervisor.pid"))?;
        write!(marker, "{}", std::process::id())
    }

    pub fn supervisor_pid(&self) -> io::Result<u32> {
        std::fs::read_to_string(self.root.join("supervisor.pid"))?
            .parse()
            .map_err(io::Error::other)
    }

    /// Reopen a scope whose previous supervisor released it after a verified
    /// stop. The rename consumes the release, so exactly one resumer wins.
    pub fn resume_supervisor(&self) -> io::Result<()> {
        self.validate_storage()?;
        if !is_plain_file(&self.root.join(RELEASED)) {
            return Err(io::Error::other("disposable scope was not released"));
        }
        let released = std::fs::read_to_string(self.root.join(RELEASED))?;
        if released.parse::<u32>().ok() != Some(self.supervisor_pid()?) {
            return Err(io::Error::other(
                "disposable release names another supervisor",
            ));
        }
        std::fs::rename(self.root.join(RELEASED), self.root.join(RESUMED))
            .map_err(|_| io::Error::other("disposable release was already consumed"))?;
        match std::fs::remove_file(self.root.join(GATEWAY_CLAIMED)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let next = self.root.join("supervisor.pid.next");
        std::fs::write(&next, std::process::id().to_string())?;
        std::fs::rename(next, self.root.join("supervisor.pid"))
    }

    /// Record that this supervisor stopped its gateway, engines and Postgres
    /// and verified their release. Only a released scope can be resumed.
    pub fn release(&self) -> io::Result<()> {
        use std::io::Write;
        let pid = self.supervisor_pid()?;
        if pid != std::process::id() {
            return Err(io::Error::other(
                "only the owning supervisor may release a disposable scope",
            ));
        }
        match std::fs::remove_file(self.root.join(RESUMED)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut marker = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.root.join(RELEASED))?;
        write!(marker, "{pid}")
    }

    pub fn claim_gateway(&self) -> io::Result<()> {
        self.require_fresh_storage()?;
        self.mark_gateway_claimed()
    }

    pub fn claim_resumed_gateway(&self) -> io::Result<()> {
        self.validate_storage()?;
        if !is_plain_file(&self.root.join(RESUMED)) {
            return Err(io::Error::other(
                "disposable resume has no consumed release",
            ));
        }
        self.mark_gateway_claimed()
    }

    pub fn claim(&self, claim: Claim) -> io::Result<()> {
        match claim {
            Claim::Fresh => self.claim_gateway(),
            Claim::Resume => self.claim_resumed_gateway(),
        }
    }

    fn mark_gateway_claimed(&self) -> io::Result<()> {
        self.supervisor_pid()?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.root.join(GATEWAY_CLAIMED))?;
        Ok(())
    }

    pub fn validate_workspace(&self, path: &Path) -> io::Result<()> {
        let workspaces = self.workspaces();
        if !path.starts_with(&workspaces)
            || path == workspaces
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(io::Error::other("workspace escapes disposable storage"));
        }
        let mut ancestor = path;
        loop {
            match std::fs::symlink_metadata(ancestor) {
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    ancestor = ancestor
                        .parent()
                        .ok_or_else(|| io::Error::other("workspace has no parent"))?;
                }
                Err(e) => return Err(e),
            }
        }
        if ancestor.canonicalize()? != ancestor {
            return Err(io::Error::other("disposable workspace contains a symlink"));
        }
        Ok(())
    }

    pub fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .current_dir(self.home())
            .env("HOME", self.home())
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("TMPDIR", self.root())
            .env("LUCIDOS_SECRET_KEY_STORE", "file")
            .env("LUCIDOS_GATEWAY_DATA", self.app_data())
            .env("LUCIDOS_PRIVATE_DIR", self.private_dir());
        if std::env::var("LUCIDOS_AGENT_SANDBOXED").as_deref() == Ok("1") {
            command.env("LUCIDOS_AGENT_SANDBOXED", "1");
        }
        command
    }
}

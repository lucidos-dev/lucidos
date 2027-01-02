//! The part of a command that shared set-up code may read and change.

use std::ffi::OsStr;

use tokio::process::Command;

/// What a shared set-up function may change, on a sandboxed command or a bare one.
pub trait CommandSetup {
    fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self;
    fn env_remove(&mut self, name: impl AsRef<OsStr>) -> &mut Self;
    #[cfg(unix)]
    fn process_group(&mut self, group: i32) -> &mut Self;
    /// The command as it stands, to read what it already sets.
    fn as_std(&self) -> &std::process::Command;
}

impl CommandSetup for Command {
    fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.env(name, value)
    }

    fn env_remove(&mut self, name: impl AsRef<OsStr>) -> &mut Self {
        self.env_remove(name)
    }

    #[cfg(unix)]
    fn process_group(&mut self, group: i32) -> &mut Self {
        self.process_group(group)
    }

    fn as_std(&self) -> &std::process::Command {
        self.as_std()
    }
}

impl CommandSetup for std::process::Command {
    fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.env(name, value)
    }

    fn env_remove(&mut self, name: impl AsRef<OsStr>) -> &mut Self {
        self.env_remove(name)
    }

    #[cfg(unix)]
    fn process_group(&mut self, group: i32) -> &mut Self {
        std::os::unix::process::CommandExt::process_group(self, group)
    }

    fn as_std(&self) -> &std::process::Command {
        self
    }
}

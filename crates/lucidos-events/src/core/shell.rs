#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BashDirectoryResolution {
    Unproven,
    ExplicitOnly,
    CurrentDirectory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOutcome {
    Exited(i32),
    Signaled(i32),
    Unknown,
}

impl TaskOutcome {
    /// INVARIANT: Classify a reaped child's status.
    ///
    /// The `signal()` check must come first: on Unix a signalled child has
    /// `code() == None`, so keying off `code()` alone collapses a signal death
    /// into the same `None` as a failed `wait()`.
    pub fn from_status(status: std::process::ExitStatus) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(sig) = status.signal() {
                return TaskOutcome::Signaled(sig);
            }
        }
        match status.code() {
            Some(code) => TaskOutcome::Exited(code),
            None => TaskOutcome::Unknown,
        }
    }

    pub fn from_wait(result: std::io::Result<std::process::ExitStatus>) -> Self {
        match result {
            Ok(status) => Self::from_status(status),
            Err(_) => TaskOutcome::Unknown,
        }
    }

    pub fn from_persisted(exit_code: Option<i32>, signal: Option<i32>) -> Self {
        match (signal, exit_code) {
            (Some(sig), _) => TaskOutcome::Signaled(sig),
            (None, Some(code)) => TaskOutcome::Exited(code),
            (None, None) => TaskOutcome::Unknown,
        }
    }

    pub fn exit_code(&self) -> Option<i32> {
        match self {
            TaskOutcome::Exited(code) => Some(*code),
            TaskOutcome::Signaled(_) | TaskOutcome::Unknown => None,
        }
    }

    pub fn signal(&self) -> Option<i32> {
        match self {
            TaskOutcome::Signaled(sig) => Some(*sig),
            TaskOutcome::Exited(_) | TaskOutcome::Unknown => None,
        }
    }

    pub fn is_success(&self) -> bool {
        matches!(self, TaskOutcome::Exited(0))
    }

    pub fn as_reported(self, abandoned: bool) -> TaskOutcome {
        if abandoned {
            TaskOutcome::Unknown
        } else {
            self
        }
    }

    pub fn describe(&self) -> String {
        match self {
            TaskOutcome::Exited(code) => match probable_signal(*code) {
                Some(name) => format!("exit code {} (probable {})", code, name),
                None => format!("exit code {}", code),
            },
            TaskOutcome::Signaled(sig) => match signal_name(*sig) {
                Some(name) => format!("killed by {} (signal {})", name, sig),
                None => format!("killed by signal {}", sig),
            },
            TaskOutcome::Unknown => "exit code unknown".to_string(),
        }
    }
}

fn probable_signal(code: i32) -> Option<&'static str> {
    if (129..=159).contains(&code) {
        signal_name(code - 128)
    } else {
        None
    }
}

pub fn signal_name(sig: i32) -> Option<&'static str> {
    match sig {
        1 => Some("SIGHUP"),
        2 => Some("SIGINT"),
        3 => Some("SIGQUIT"),
        6 => Some("SIGABRT"),
        9 => Some("SIGKILL"),
        11 => Some("SIGSEGV"),
        13 => Some("SIGPIPE"),
        15 => Some("SIGTERM"),
        _ => None,
    }
}

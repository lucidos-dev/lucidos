use std::fs::File;
use std::io::{Read, Seek};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const SHORT_TIMEOUT: Duration = Duration::from_secs(120);
const BULK_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn run(
    command: &mut Command,
    destination: Option<File>,
    timeout: Duration,
) -> Result<Output, BoxError> {
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let capture = destination.is_none();
    command
        .stdout(destination.unwrap_or(stdout.try_clone()?))
        .stderr(stderr.try_clone()?)
        .process_group(0);
    let mut child = command.spawn()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            result => {
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(match result {
                    Err(error) => error.into(),
                    _ => "cleanup subprocess exceeded its deadline".into(),
                });
            }
        }
    };
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let mut output = Output {
        status,
        stdout: vec![],
        stderr: vec![],
    };
    if capture {
        stdout.rewind()?;
        stdout.read_to_end(&mut output.stdout)?;
    }
    stderr.rewind()?;
    stderr.read_to_end(&mut output.stderr)?;
    Ok(output)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SHORT_TIMEOUT_FOR_TESTS: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// Shortens the limit of `cleanup_output` for the rest of this test thread.
#[cfg(any(test, feature = "test-support"))]
pub fn shorten_timeout_for_test(timeout: Duration) {
    SHORT_TIMEOUT_FOR_TESTS.set(Some(timeout));
}

fn short_timeout() -> Duration {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(timeout) = SHORT_TIMEOUT_FOR_TESTS.get() {
        return timeout;
    }
    SHORT_TIMEOUT
}

pub trait CleanupCommand {
    /// For quick queries only. Work that grows with the data takes a bulk call.
    fn cleanup_output(&mut self) -> Result<Output, BoxError>;
    fn cleanup_output_to(&mut self, file: File) -> Result<Output, BoxError>;
    fn cleanup_bulk_output(&mut self) -> Result<Output, BoxError>;
}

impl CleanupCommand for Command {
    fn cleanup_bulk_output(&mut self) -> Result<Output, BoxError> {
        run(self, None, BULK_TIMEOUT)
    }

    fn cleanup_output(&mut self) -> Result<Output, BoxError> {
        run(self, None, short_timeout())
    }

    fn cleanup_output_to(&mut self, file: File) -> Result<Output, BoxError> {
        run(self, Some(file), BULK_TIMEOUT)
    }
}

#[cfg(unix)]
pub fn single_process_pid(pid: u32) -> Option<libc::pid_t> {
    libc::pid_t::try_from(pid).ok().filter(|p| *p > 0)
}

#[cfg(unix)]
pub fn other_program_at_pid(pid: libc::pid_t, expected: &str) -> Option<PathBuf> {
    pid_executable(pid).filter(|exe| !executable_is_named(exe, expected))
}

#[cfg(unix)]
pub fn pid_runs(pid: libc::pid_t, expected: &str) -> bool {
    pid_executable(pid).is_some_and(|exe| executable_is_named(&exe, expected))
}

#[cfg(unix)]
fn executable_is_named(exe: &Path, expected: &str) -> bool {
    let Some(name) = exe.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.strip_suffix(" (deleted)").unwrap_or(name) == expected
}

#[cfg(target_os = "macos")]
fn pid_executable(pid: libc::pid_t) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is writable and its length is passed alongside it.
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (len > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len as usize])))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn pid_executable(pid: libc::pid_t) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn only_a_positive_pid_is_a_kill_target() {
        assert_eq!(single_process_pid(0), None);
        assert_eq!(single_process_pid(u32::MAX), None);
        assert_eq!(single_process_pid(1 << 31), None);
        assert_eq!(single_process_pid(4242), Some(4242));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_is_recognised_by_its_file_name_alone() {
        let engine = "lucidos-engine";
        assert!(executable_is_named(
            Path::new("/opt/x/runtime/lucidos-engine"),
            engine
        ));
        assert!(executable_is_named(
            Path::new("/tmp/lucidos-engine (deleted)"),
            engine
        ));
        assert!(!executable_is_named(Path::new("/bin/sleep"), engine));
        assert!(!executable_is_named(
            Path::new("/tmp/lucidos-engine-old"),
            engine
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_reused_pid_is_named_by_what_it_now_runs() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let pid = single_process_pid(child.id()).expect("a positive pid");
        let exe = pid_executable(pid);
        let other = other_program_at_pid(pid, "lucidos-engine");
        let name = exe
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let itself = other_program_at_pid(pid, &name);
        let _ = child.kill();
        let _ = child.wait();
        assert!(exe.is_some(), "a live child's executable must be readable");
        assert_eq!(other, exe);
        assert_eq!(itself, None);
    }

    #[test]
    fn successful_parent_cannot_leave_an_archive_writer_running() {
        let root = tempfile::tempdir().unwrap();
        let late = root.path().join("late");
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "(sleep 0.2; printf corrupt > \"$1\") &",
            "cleanup-test",
        ]);
        command.arg(&late);
        let output = run(&mut command, None, Duration::from_secs(5)).unwrap();
        assert!(output.status.success());
        std::thread::sleep(Duration::from_millis(400));
        assert!(!late.exists());
    }

    #[test]
    fn captures_large_output_and_failure_without_pipe_deadlock() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "dd if=/dev/zero bs=1024 count=256 2>/dev/null; printf failure >&2; false",
        ]);
        let output = run(&mut command, None, Duration::from_secs(5)).unwrap();
        assert!(!output.status.success());
        assert_eq!(output.stdout.len(), 256 * 1024);
        assert_eq!(output.stderr, b"failure");
    }

    #[test]
    fn timeout_returns_error_and_reaps_its_child() {
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 60"]);
        let start = Instant::now();
        let error = run(&mut command, None, Duration::from_millis(50)).unwrap_err();
        assert!(error.to_string().contains("deadline"));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn dump_output_stays_in_file_and_stdin_can_be_a_file() {
        use std::io::Write;
        let mut input = tempfile::tempfile().unwrap();
        input.write_all(b"recovery data").unwrap();
        input.rewind().unwrap();
        let mut destination = tempfile::tempfile().unwrap();
        let mut command = Command::new("cat");
        command.stdin(input);
        let output = run(
            &mut command,
            Some(destination.try_clone().unwrap()),
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        destination.rewind().unwrap();
        let mut bytes = Vec::new();
        destination.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"recovery data");
    }
}

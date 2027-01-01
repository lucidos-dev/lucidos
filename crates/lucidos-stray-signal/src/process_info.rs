//! Reads one process's parent, owner, name, executable and argv outside
//! the signal handler. Each OS asks its kernel's own record.

pub(crate) const ARGV_CAP_BYTES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessInfo {
    pub parent_pid: i32,
    pub uid: Option<u32>,
    pub name: Option<String>,
    pub exe: Option<String>,
    pub argv: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LookupError {
    Gone,
    Failed,
}

/// Joins NUL-separated arguments with spaces, capped at
/// `ARGV_CAP_BYTES` on a character boundary.
pub(crate) fn join_argv<'a>(args: impl Iterator<Item = &'a [u8]>) -> Option<String> {
    let joined = args
        .filter(|arg| !arg.is_empty())
        .map(String::from_utf8_lossy)
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() {
        return None;
    }
    let cut = joined.floor_char_boundary(ARGV_CAP_BYTES);
    Some(joined[..cut].to_string())
}

#[cfg(target_os = "linux")]
pub(crate) fn read(pid: i32) -> Result<ProcessInfo, LookupError> {
    use std::io::ErrorKind;

    let base = format!("/proc/{pid}");
    let raw = std::fs::read(format!("{base}/stat")).map_err(|err| match err.kind() {
        ErrorKind::NotFound => LookupError::Gone,
        _ => LookupError::Failed,
    })?;
    let stat = crate::proc_stat::parse(&raw).ok_or(LookupError::Failed)?;
    let uid = std::fs::read_to_string(format!("{base}/status"))
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Uid:"))
                .and_then(|ids| ids.split_whitespace().next())
                .and_then(|real| real.parse().ok())
        });
    let exe = std::fs::read_link(format!("{base}/exe"))
        .ok()
        .map(|path| path.to_string_lossy().into_owned());
    let argv = std::fs::read(format!("{base}/cmdline"))
        .ok()
        .and_then(|raw| join_argv(raw.split(|b| *b == 0)));
    Ok(ProcessInfo {
        parent_pid: stat.parent_pid,
        uid,
        name: Some(String::from_utf8_lossy(stat.name).into_owned()),
        exe,
        argv,
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn read(pid: i32) -> Result<ProcessInfo, LookupError> {
    // SAFETY: a zeroed plain-data struct, sized for the call.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: the buffer is `size` bytes and owned by this frame.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if read != size {
        return Err(match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => LookupError::Gone,
            _ => LookupError::Failed,
        });
    }
    let name = c_chars(if info.pbi_name[0] != 0 {
        &info.pbi_name
    } else {
        &info.pbi_comm
    });
    Ok(ProcessInfo {
        parent_pid: info.pbi_ppid as i32,
        uid: Some(info.pbi_uid),
        name,
        exe: executable_path(pid),
        argv: procargs_argv(pid),
    })
}

#[cfg(target_os = "macos")]
fn c_chars(raw: &[libc::c_char]) -> Option<String> {
    let bytes: Vec<u8> = raw
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(target_os = "macos")]
fn executable_path(pid: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is as large as the length passed.
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&buf[..len as usize]).into_owned())
}

/// `KERN_PROCARGS2` returns `argc`, the executable path, NUL padding, then
/// `argc` NUL-terminated arguments and the environment.
#[cfg(target_os = "macos")]
fn procargs_argv(pid: i32) -> Option<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: a size query with a null buffer.
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok != 0 || size < 4 {
        return None;
    }
    let mut buf = vec![0u8; size];
    // SAFETY: the buffer holds `size` bytes.
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok != 0 || size < 4 {
        return None;
    }
    parse_procargs(&buf[..size])
}

#[cfg(target_os = "macos")]
fn parse_procargs(raw: &[u8]) -> Option<String> {
    let argc = i32::from_ne_bytes(raw.get(..4)?.try_into().ok()?);
    let rest = &raw[4..];
    let exe_end = rest.iter().position(|b| *b == 0)?;
    let args_start = exe_end + rest[exe_end..].iter().position(|b| *b != 0)?;
    let args = rest[args_start..]
        .split(|b| *b == 0)
        .take(usize::try_from(argc).ok()?);
    join_argv(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_is_capped_on_a_character_boundary() {
        let long = "ø".repeat(ARGV_CAP_BYTES);
        let joined = join_argv([long.as_bytes()].into_iter()).unwrap();
        assert!(joined.len() <= ARGV_CAP_BYTES);
        assert!(joined.chars().all(|c| c == 'ø'));
    }

    #[test]
    fn the_running_test_reads_its_own_parent_and_name() {
        let info = read(std::process::id() as i32).unwrap();
        // SAFETY: getppid has no preconditions.
        assert_eq!(info.parent_pid, unsafe { libc::getppid() });
        assert!(info.name.is_some());
        assert!(info.argv.is_some());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn procargs_keep_only_argc_arguments() {
        let mut raw = 2i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(b"/bin/sh\0\0\0sh\0-c\0HOME=/x\0");
        assert_eq!(parse_procargs(&raw).as_deref(), Some("sh -c"));
    }
}

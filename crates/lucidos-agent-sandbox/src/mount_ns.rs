use std::path::{Path, PathBuf};

pub fn outermost_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut real: Vec<PathBuf> = roots
        .iter()
        .filter_map(|root| std::fs::canonicalize(root).ok())
        .collect();
    real.sort_by_key(|root| root.components().count());
    let mut out: Vec<PathBuf> = Vec::new();
    for root in real {
        if !out.iter().any(|kept| root.starts_with(kept)) {
            out.push(root);
        }
    }
    out
}

pub fn confines(roots: &[PathBuf]) -> bool {
    !roots.iter().any(|root| root == Path::new("/"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountNamespaceCause {
    AppArmorMissingProfile,
    AppArmorProfile {
        profile: String,
        step: MountStep,
        starting_profile: Option<String>,
    },
    ProbeIncomplete,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MountStep {
    Unshare,
    Setgroups,
    UidMap,
    GidMap,
    MountPropagation,
    OpenTree,
    MountReadOnly,
    MoveMount,
    RejoinCwd,
}

impl std::fmt::Display for MountStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unshare => "unshare",
            Self::Setgroups => "setgroups",
            Self::UidMap => "uid_map",
            Self::GidMap => "gid_map",
            Self::MountPropagation => "mount (change propagation)",
            Self::OpenTree => "open_tree",
            Self::MountReadOnly => "mount_setattr",
            Self::MoveMount => "move_mount",
            Self::RejoinCwd => "chdir",
        })
    }
}

#[cfg(target_os = "linux")]
pub use sys::{availability, ReadOnlyOutside};

#[cfg(target_os = "linux")]
mod sys {
    use super::{MountNamespaceCause, MountStep};
    use std::ffi::{CStr, CString};
    use std::fs::File;
    use std::io::{self, Read as _};
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    const SYS_OPEN_TREE: libc::c_long = 428;
    const SYS_MOVE_MOUNT: libc::c_long = 429;
    const SYS_MOUNT_SETATTR: libc::c_long = 442;
    const OPEN_TREE_CLONE: libc::c_uint = 1;
    const AT_RECURSIVE: libc::c_uint = 0x8000;
    const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 0x4;
    const MOUNT_ATTR_RDONLY: u64 = 0x1;

    #[repr(C)]
    struct MountAttr {
        attr_set: u64,
        attr_clr: u64,
        propagation: u64,
        userns_fd: u64,
    }

    pub struct ReadOnlyOutside {
        roots: Vec<CString>,
        scoped: bool,
        protected: Vec<CString>,
        scratch_parents: Vec<CString>,
        clones: Vec<libc::c_int>,
        uid_map: Vec<u8>,
        gid_map: Vec<u8>,
    }

    impl ReadOnlyOutside {
        pub fn new(write_roots: &[PathBuf]) -> io::Result<Option<Self>> {
            Self::for_policy(Some(write_roots), &[], &[])
        }

        pub fn for_policy(
            scope: Option<&[PathBuf]>,
            protected: &[PathBuf],
            scratch: &[PathBuf],
        ) -> io::Result<Option<Self>> {
            let mut roots = super::outermost_roots(scope.unwrap_or_default());
            let scoped = scope.is_some() && super::confines(&roots);
            if !scoped {
                roots.clear();
            }
            if !scoped && protected.is_empty() && scratch.is_empty() {
                return Ok(None);
            }
            let mut scratch_parents = Vec::new();
            for dir in scratch {
                let parent = dir
                    .parent()
                    .filter(|p| p.parent().is_some())
                    .ok_or_else(|| io::Error::other("Invalid scratch parent"))?;
                if dir.canonicalize()? != *dir || roots.iter().any(|root| parent.starts_with(root))
                {
                    return Err(io::Error::other(
                        "Scratch moved or overlaps a writable mount",
                    ));
                }
                if !scoped {
                    scratch_parents.push(CString::new(parent.as_os_str().as_bytes())?);
                    roots.push(dir.clone());
                }
            }
            let protected = protected
                .iter()
                .map(|root| {
                    if root.canonicalize()? != *root || root.parent().is_none() {
                        return Err(io::Error::other("Protected directory moved"));
                    }
                    Ok(CString::new(root.as_os_str().as_bytes())?)
                })
                .collect::<io::Result<Vec<_>>>()?;
            let roots = roots
                .iter()
                .map(|root| CString::new(root.as_os_str().as_bytes()))
                .collect::<Result<Vec<_>, _>>()?;
            // SAFETY: neither call can fail.
            let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
            Ok(Some(ReadOnlyOutside {
                scoped,
                protected,
                scratch_parents,
                clones: vec![-1; roots.len()],
                roots,
                uid_map: format!("{uid} {uid} 1\n").into_bytes(),
                gid_map: format!("{gid} {gid} 1\n").into_bytes(),
            }))
        }

        pub fn enter(&mut self) -> io::Result<()> {
            self.enter_checked().map_err(|(_, error)| error)
        }

        fn enter_checked(&mut self) -> Result<(), (MountStep, io::Error)> {
            use MountStep::*;

            // SAFETY: integer flags only.
            check(unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) })
                .map_err(|err| (Unshare, err))?;
            write_proc(c"/proc/self/setgroups", b"deny").map_err(|err| (Setgroups, err))?;
            write_proc(c"/proc/self/uid_map", &self.uid_map).map_err(|err| (UidMap, err))?;
            write_proc(c"/proc/self/gid_map", &self.gid_map).map_err(|err| (GidMap, err))?;
            // SAFETY: null source, type and data are valid for a propagation
            // change.
            check(unsafe {
                libc::mount(
                    std::ptr::null(),
                    c"/".as_ptr(),
                    std::ptr::null(),
                    libc::MS_REC | libc::MS_PRIVATE,
                    std::ptr::null(),
                )
            })
            .map_err(|err| (MountPropagation, err))?;
            for (root, clone) in self.roots.iter().zip(self.clones.iter_mut()) {
                // SAFETY: a NUL-terminated path; the result is checked.
                let fd = unsafe {
                    libc::syscall(
                        SYS_OPEN_TREE,
                        libc::AT_FDCWD,
                        root.as_ptr(),
                        OPEN_TREE_CLONE | AT_RECURSIVE | libc::O_CLOEXEC as libc::c_uint,
                    )
                };
                check_long(fd).map_err(|err| (OpenTree, err))?;
                *clone = fd as libc::c_int;
            }
            let attr = MountAttr {
                attr_set: MOUNT_ATTR_RDONLY,
                attr_clr: 0,
                propagation: 0,
                userns_fd: 0,
            };
            let read_only = |path: &CStr| {
                // SAFETY: `attr` outlives the call and its size is passed.
                check_long(unsafe {
                    libc::syscall(
                        SYS_MOUNT_SETATTR,
                        libc::AT_FDCWD,
                        path.as_ptr(),
                        AT_RECURSIVE,
                        &attr as *const MountAttr,
                        std::mem::size_of::<MountAttr>(),
                    )
                })
                .map_err(|err| (MountReadOnly, err))
            };
            let protect = |root: &CStr| {
                // SAFETY: both paths are live and bind mounts ignore type and data.
                check(unsafe {
                    libc::mount(
                        root.as_ptr(),
                        root.as_ptr(),
                        std::ptr::null(),
                        libc::MS_BIND | libc::MS_REC,
                        std::ptr::null(),
                    )
                })
                .map_err(|err| (MoveMount, err))?;
                read_only(root)
            };
            if self.scoped {
                read_only(c"/")?;
            }
            for parent in &self.scratch_parents {
                protect(parent)?;
            }
            for (root, clone) in self.roots.iter().zip(&self.clones) {
                // SAFETY: an open clone descriptor and NUL-terminated paths.
                check_long(unsafe {
                    libc::syscall(
                        SYS_MOVE_MOUNT,
                        *clone,
                        c"".as_ptr(),
                        libc::AT_FDCWD,
                        root.as_ptr(),
                        MOVE_MOUNT_F_EMPTY_PATH,
                    )
                })
                .map_err(|err| (MoveMount, err))?;
                // SAFETY: the descriptor is ours and no longer needed.
                unsafe { libc::close(*clone) };
            }
            for root in &self.protected {
                // Apply the denial last, including inside restored writable mounts.
                protect(root)?;
            }
            rejoin_cwd().map_err(|err| (RejoinCwd, err))
        }
    }

    fn rejoin_cwd() -> io::Result<()> {
        let mut cwd = [0 as libc::c_char; libc::PATH_MAX as usize];
        // SAFETY: the buffer and its length match. The syscall has no allocating fallback.
        let rc = unsafe { libc::syscall(libc::SYS_getcwd, cwd.as_mut_ptr(), cwd.len()) };
        if rc < 0 || cwd[0] != b'/' as libc::c_char {
            return Ok(());
        }
        // SAFETY: getcwd wrote a NUL-terminated absolute path.
        check(unsafe { libc::chdir(cwd.as_ptr()) })
    }

    fn write_proc(path: &CStr, contents: &[u8]) -> io::Result<()> {
        // SAFETY: a NUL-terminated path; the result is checked.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
        check(fd)?;
        // SAFETY: an open descriptor and a buffer of the given length.
        let written = unsafe { libc::write(fd, contents.as_ptr().cast(), contents.len()) };
        let result = if written == contents.len() as isize {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        };
        // SAFETY: the descriptor is ours.
        unsafe { libc::close(fd) };
        result
    }

    fn check(rc: libc::c_int) -> io::Result<()> {
        check_long(rc.into())
    }

    fn check_long(rc: libc::c_long) -> io::Result<()> {
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn availability() -> Result<(), MountNamespaceCause> {
        static SUPPORTED: OnceLock<Result<(), MountNamespaceCause>> = OnceLock::new();
        if let Some(known) = SUPPORTED.get() {
            return known.clone();
        }
        let answer = trial().ok_or(MountNamespaceCause::ProbeIncomplete)?;
        SUPPORTED.get_or_init(|| answer).clone()
    }

    fn trial() -> Option<Result<(), MountNamespaceCause>> {
        let mut trial = ReadOnlyOutside::new(&[PathBuf::from("/dev")]).ok()??;
        // SAFETY: the closure uses stack buffers and prebuilt mounts only.
        let outcome = unsafe {
            fork_probe(|| {
                let mut report = TrialReport::default();
                read_label(report.before());
                let (step, err) = trial.enter_checked().err()?;
                report.record(step, err.raw_os_error().unwrap_or(0));
                read_label(report.after());
                Some(report)
            })
        }?;
        Some(outcome.map_err(|report| {
            let restricted =
                std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
                    .is_ok_and(|value| value.trim() == "1");
            report.cause(restricted)
        }))
    }

    const LABEL_SIZE: usize = 1024;
    const HEADER_SIZE: usize = 1 + size_of::<i32>();
    const REPORT_SIZE: usize = HEADER_SIZE + 2 * LABEL_SIZE;
    // INVARIANT: the report fits in an empty pipe even before the parent reads.
    const _: () = assert!(REPORT_SIZE <= libc::PIPE_BUF);

    #[derive(Debug)]
    struct TrialReport([u8; REPORT_SIZE]);

    impl Default for TrialReport {
        fn default() -> Self {
            Self([0; REPORT_SIZE])
        }
    }

    impl TrialReport {
        fn record(&mut self, step: MountStep, errno: i32) {
            self.0[0] = step as u8;
            self.0[1..HEADER_SIZE].copy_from_slice(&errno.to_ne_bytes());
        }

        fn before(&mut self) -> &mut [u8] {
            &mut self.0[HEADER_SIZE..HEADER_SIZE + LABEL_SIZE]
        }

        fn after(&mut self) -> &mut [u8] {
            &mut self.0[HEADER_SIZE + LABEL_SIZE..]
        }

        fn cause(&self, restricted: bool) -> MountNamespaceCause {
            use MountStep::*;
            let steps = [
                Unshare,
                Setgroups,
                UidMap,
                GidMap,
                MountPropagation,
                OpenTree,
                MountReadOnly,
                MoveMount,
                RejoinCwd,
            ];
            let Some(&step) = steps.get(usize::from(self.0[0])) else {
                return MountNamespaceCause::Other;
            };
            let errno = i32::from_ne_bytes(self.0[1..HEADER_SIZE].try_into().unwrap());
            let (before, after) = self.0[HEADER_SIZE..].split_at(LABEL_SIZE);
            classify(step, errno, label(before), label(after), restricted)
        }
    }

    fn label(buf: &[u8]) -> &str {
        CStr::from_bytes_until_nul(buf)
            .ok()
            .and_then(|label| label.to_str().ok())
            .unwrap_or_default()
    }

    fn read_label(buf: &mut [u8]) {
        for path in [
            c"/proc/thread-self/attr/apparmor/current",
            c"/proc/self/attr/current",
        ] {
            // SAFETY: path is a NUL-terminated constant.
            let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
            if fd >= 0 {
                // SAFETY: fd is open; buf is writable for the supplied length.
                let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                // SAFETY: the descriptor is ours.
                unsafe { libc::close(fd) };
                if n > 0 && (n as usize) < buf.len() {
                    buf[n as usize] = 0;
                    return;
                }
            }
        }
        buf[0] = 0;
    }

    fn classify(
        step: MountStep,
        errno: i32,
        before: &str,
        after: &str,
        restricted: bool,
    ) -> MountNamespaceCause {
        use MountNamespaceCause::*;

        if errno != libc::EACCES {
            return Other;
        }
        let (before, after) = (before.trim_end_matches('\n'), after.trim_end_matches('\n'));
        let default_label = after == "unprivileged_userns (enforce)";
        let restricted_unshare = restricted && step == MountStep::Unshare && before == after;
        if before == "unconfined" && (default_label || restricted_unshare) {
            return AppArmorMissingProfile;
        }
        let profile = profile_name(after, " (enforce)").or_else(|| {
            if restricted_unshare {
                profile_name(after, " (unconfined)")
            } else {
                None
            }
        });
        let Some(profile) = profile else { return Other };
        let starting_profile = if default_label {
            profile_name(before, " (unconfined)").map(str::to_owned)
        } else {
            None
        };
        AppArmorProfile {
            profile: profile.to_owned(),
            step,
            starting_profile,
        }
    }

    fn profile_name<'a>(label: &'a str, mode_suffix: &str) -> Option<&'a str> {
        label
            .strip_suffix(mode_suffix)
            .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
    }

    // SAFETY: the callback must allocate nothing and take no locks. Its child
    // returns through `_exit`, never through Rust destructors.
    unsafe fn fork_probe(
        child: impl FnOnce() -> Option<TrialReport>,
    ) -> Option<Result<(), TrialReport>> {
        let mut fds = [-1; 2];
        // SAFETY: fds holds two writable integers.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
            return None;
        }
        // SAFETY: pipe2 gave us two distinct descriptors.
        let (mut reader, writer) =
            unsafe { (File::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        // SAFETY: the child runs the supplied callback under the contract above.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return None;
        }
        if pid == 0 {
            let code = match child() {
                None => 0,
                Some(report) => {
                    // SAFETY: the descriptor is open and the byte array is initialized.
                    let n = unsafe {
                        libc::write(writer.as_raw_fd(), report.0.as_ptr().cast(), REPORT_SIZE)
                    };
                    if n == REPORT_SIZE as isize {
                        1
                    } else {
                        2
                    }
                }
            };
            // SAFETY: ends the forked child without running destructors.
            unsafe { libc::_exit(code) }
        }

        drop(writer);
        let mut status = 0;
        loop {
            // SAFETY: waits for the child forked above.
            let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
            if rc == pid {
                break;
            }
            if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                return None;
            }
        }
        if !libc::WIFEXITED(status) {
            return None;
        }
        match libc::WEXITSTATUS(status) {
            0 => Some(Ok(())),
            1 => {
                let mut report = TrialReport::default();
                reader.read_exact(&mut report.0).ok()?;
                Some(Err(report))
            }
            _ => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use MountNamespaceCause::{AppArmorMissingProfile, AppArmorProfile, Other};
        use MountStep::*;

        #[test]
        fn mount_namespace_cause_needs_apparmor_evidence() {
            let bare = "unconfined\n";
            let default = "unprivileged_userns (enforce)\n";
            let named = "local-lucidos (enforce)\n";
            let named_unconfined = "local-lucidos (unconfined)\n";
            let named_refusal = |step| AppArmorProfile {
                profile: "local-lucidos".into(),
                step,
                starting_profile: None,
            };
            use libc::{EACCES, ENOSYS, EPERM};
            for (step, errno, before, after, restricted, expected) in [
                (
                    Setgroups,
                    EACCES,
                    bare,
                    default,
                    false,
                    AppArmorMissingProfile,
                ),
                (Unshare, EACCES, bare, bare, true, AppArmorMissingProfile),
                (Unshare, EACCES, bare, bare, false, Other),
                (
                    Unshare,
                    EACCES,
                    named_unconfined,
                    named_unconfined,
                    true,
                    named_refusal(Unshare),
                ),
                (
                    Unshare,
                    EACCES,
                    named_unconfined,
                    named_unconfined,
                    false,
                    Other,
                ),
                (
                    Setgroups,
                    EACCES,
                    named_unconfined,
                    default,
                    true,
                    AppArmorProfile {
                        profile: "unprivileged_userns".into(),
                        step: Setgroups,
                        starting_profile: Some("local-lucidos".into()),
                    },
                ),
                (Unshare, EPERM, bare, bare, true, Other),
                (Unshare, EACCES, "", "", true, Other),
                (Unshare, EACCES, named, named, true, named_refusal(Unshare)),
                (
                    Setgroups,
                    EACCES,
                    named,
                    named,
                    true,
                    named_refusal(Setgroups),
                ),
                (UidMap, EACCES, named, named, true, named_refusal(UidMap)),
                (
                    MountPropagation,
                    EACCES,
                    named,
                    named,
                    true,
                    named_refusal(MountPropagation),
                ),
                (MountPropagation, EPERM, named, named, true, Other),
                (MountPropagation, EPERM, bare, default, true, Other),
                (MountReadOnly, ENOSYS, named, named, true, Other),
                (
                    Unshare,
                    EACCES,
                    "local-lucidos (complain)",
                    "local-lucidos (complain)",
                    true,
                    Other,
                ),
            ] {
                assert_eq!(
                    classify(step, errno, before, after, restricted),
                    expected,
                    "{step:?}, {errno}, {before:?} -> {after:?}, restricted: {restricted}"
                );
            }
        }

        #[test]
        fn mount_namespace_trial_reports_an_injected_child_failure() {
            // SAFETY: the injected child only writes to a stack buffer.
            let report = unsafe {
                fork_probe(|| {
                    let mut report = TrialReport::default();
                    report.record(Setgroups, libc::EACCES);
                    report.before()[..10].copy_from_slice(b"unconfined");
                    report.after()[..29].copy_from_slice(b"unprivileged_userns (enforce)");
                    Some(report)
                })
            };
            assert_eq!(
                report.unwrap().unwrap_err().cause(false),
                AppArmorMissingProfile
            );
            // SAFETY: the success callback does not allocate or lock.
            assert!(unsafe { fork_probe(|| None) }.unwrap().is_ok());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_outermost_existing_roots_get_a_clone() {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        std::fs::create_dir_all(top.join("ws/inner")).unwrap();
        std::fs::create_dir(top.join("grant")).unwrap();
        let roots = outermost_roots(&[
            top.join("ws/inner"),
            top.join("missing"),
            top.join("ws"),
            top.join("grant"),
            top.join("ws"),
        ]);
        assert_eq!(roots, vec![top.join("ws"), top.join("grant")]);
    }

    #[test]
    fn a_scope_holding_the_root_confines_nothing() {
        assert!(!confines(&outermost_roots(&["/".into(), "/tmp".into()])));
        assert!(confines(&outermost_roots(&["/tmp".into()])));
    }
}

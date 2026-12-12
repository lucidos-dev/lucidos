use std::path::{Path, PathBuf};

use uuid::Uuid;

/// The `reason` slug a refusal carries while the switch is off. A client
/// shows the off state for it, never a retry.
pub const DISABLED_REASON: &str = "terminal-disabled";

/// Whether the workspace has the thread terminal turned on. Read from the
/// store on every call, so a flip binds the next request.
pub async fn switch_is_on(pool: &sqlx::PgPool) -> bool {
    crate::core::prefs::TERMINAL_ENABLED.read(pool).await
}

/// The latest bracketed-paste switch in `data`, keeping a short tail so a
/// sequence split across two reads still counts.
pub fn bracketed_paste_change(tail: &mut Vec<u8>, data: &[u8]) -> Option<bool> {
    const ON: &[u8] = b"\x1b[?2004h";
    const OFF: &[u8] = b"\x1b[?2004l";
    let mut window = std::mem::take(tail);
    window.extend_from_slice(data);
    let last = |needle: &[u8]| window.windows(needle.len()).rposition(|w| w == needle);
    let change = match (last(ON), last(OFF)) {
        (Some(on), Some(off)) => Some(on > off),
        (Some(_), None) => Some(true),
        (None, Some(_)) => Some(false),
        (None, None) => None,
    };
    let keep = window.len().saturating_sub(ON.len() - 1);
    *tail = window.split_off(keep);
    change
}

fn sidecar_dir(workspace: &Path) -> PathBuf {
    workspace.join(".lucidos").join("terminals")
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Sidecar {
    thread_id: Uuid,
    pid: u32,
}

/// Record a live shell so boot recovery can sweep it after a crash.
pub fn write_sidecar(workspace: &Path, terminal_id: Uuid, thread_id: Uuid, pid: u32) {
    let dir = sidecar_dir(workspace);
    let written = std::fs::create_dir_all(&dir).and_then(|()| {
        let body =
            serde_json::to_vec(&Sidecar { thread_id, pid }).map_err(std::io::Error::other)?;
        std::fs::write(dir.join(format!("{terminal_id}.json")), body)
    });
    if let Err(e) = written {
        crate::log!(
            "[Terminal] could not write the sidecar for {}: {}",
            terminal_id,
            lucidos_diagnostic_log::private(e.to_string())
        );
    }
}

pub fn remove_sidecar(workspace: &Path, terminal_id: Uuid) {
    let path = sidecar_dir(workspace).join(format!("{terminal_id}.json"));
    if let Err(e) = std::fs::remove_file(&path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            crate::log!(
                "[Terminal] could not remove the sidecar for {}: {}",
                terminal_id,
                lucidos_diagnostic_log::private(e.to_string())
            );
        }
    }
}

/// Sweep shells a crashed engine left behind, and any job that outlived its
/// shell in the same session. A pid reused by another process is never
/// signalled.
pub fn sweep_orphaned_shells(workspace: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(sidecar_dir(workspace)) else {
        return 0;
    };
    let mut swept = 0;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if let Some(sidecar) = std::fs::read(&path)
            .ok()
            .and_then(|body| serde_json::from_slice::<Sidecar>(&body).ok())
        {
            if session_is_ours(sidecar.pid) {
                crate::runtime::pty::kill_session(sidecar.pid);
                swept += 1;
            }
        }
        if let Err(e) = std::fs::remove_file(&path) {
            crate::log!(
                "[Terminal] could not remove {}: {}",
                lucidos_diagnostic_log::private(path.display().to_string()),
                lucidos_diagnostic_log::private(e.to_string())
            );
        }
    }
    swept
}

/// A live pid still leading its own session is the shell. A dead one leaves
/// its session id unreusable while members remain, so they are its jobs.
fn session_is_ours(pid: u32) -> bool {
    // SAFETY: getsid only reads the kernel's record of a pid.
    let (own_session, sid) = unsafe { (libc::getsid(0), libc::getsid(pid as libc::pid_t)) };
    pid > 1
        && pid as libc::pid_t != own_session
        && (!crate::runtime::pty::is_alive(pid) || sid == pid as libc::pid_t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bracketed_paste_follows_the_last_switch_even_across_reads() {
        let mut tail = Vec::new();
        assert_eq!(
            bracketed_paste_change(&mut tail, b"prompt \x1b[?2004h$ "),
            Some(true)
        );
        assert_eq!(bracketed_paste_change(&mut tail, b"ls\r\n\x1b[?20"), None);
        assert_eq!(
            bracketed_paste_change(&mut tail, b"04l output"),
            Some(false)
        );
        assert_eq!(
            bracketed_paste_change(&mut tail, b"\x1b[?2004l\x1b[?2004h"),
            Some(true)
        );
    }

    #[test]
    fn a_sidecar_whose_pid_no_longer_leads_a_session_is_removed_unsignalled() {
        let dir = tempfile::tempdir().unwrap();
        let own = std::process::id();
        write_sidecar(dir.path(), Uuid::new_v4(), Uuid::new_v4(), own);
        assert!(!session_is_ours(own), "the test runner leads no session");
        assert_eq!(sweep_orphaned_shells(dir.path()), 0);
        assert_eq!(
            std::fs::read_dir(sidecar_dir(dir.path())).unwrap().count(),
            0
        );
    }
}

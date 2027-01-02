//! What `/proc` says about a process.

use std::path::PathBuf;

pub fn path(pid: i32, entry: &str) -> PathBuf {
    PathBuf::from(format!("/proc/{pid}/{entry}"))
}

pub fn name(pid: i32) -> Option<String> {
    let name = std::fs::read_to_string(path(pid, "comm")).ok()?;
    Some(name.trim_end_matches('\n').to_string())
}

/// One field of `/proc/<pid>/status`. Threads have a file of their own there.
pub fn status(pid: &str, field: &str) -> Option<String> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let mut lines = status.lines();
    let value = lines.find_map(|line| line.strip_prefix(field)?.strip_prefix(':'))?;
    Some(value.trim().to_string())
}

/// Whether any of the user ids of `pid` is `uid`. An unreadable process may.
pub fn runs_as(pid: i32, uid: u32) -> bool {
    let ids = status(&pid.to_string(), "Uid");
    ids.is_none_or(|ids| ids.split_whitespace().any(|id| id.parse() == Ok(uid)))
}

/// How many seccomp filters `pid` has. No process can lower its own count.
pub fn filters(pid: &str) -> Option<u32> {
    status(pid, "Seccomp_filters")?.parse().ok()
}

/// The fields of `/proc/<pid>/stat` from the third on, numbered as in proc(5).
pub struct Stat(Vec<String>);

impl Stat {
    pub fn read(pid: &str) -> Option<Stat> {
        Self::parse(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    fn parse(line: &str) -> Option<Stat> {
        let (_, rest) = line.rsplit_once(')')?;
        Some(Stat(rest.split_whitespace().map(str::to_string).collect()))
    }

    pub fn field<T: std::str::FromStr>(&self, number: usize) -> Option<T> {
        self.0.get(number - 3)?.parse().ok()
    }

    pub fn parent(&self) -> Option<i32> {
        self.field(4)
    }
}

/// `pid` and each process above it, nearest first.
pub fn line_from(pid: i32) -> impl Iterator<Item = i32> {
    const DEEPEST: usize = 512;
    std::iter::successors(Some(pid), |pid| Stat::read(&pid.to_string())?.parent())
        .take_while(|pid| *pid > 0)
        .take(DEEPEST)
}

/// Every process here.
pub fn all() -> impl Iterator<Item = i32> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
}

/// Whether a TCP server listens on one of `ports` in this network namespace.
/// `true` where the kernel does not say.
pub fn listens_on(ports: &[u16]) -> bool {
    const LISTENING: &str = "0A";
    let any = |table: String| {
        table.lines().skip(1).any(|line| {
            let mut words = line.split_whitespace().skip(1);
            let port = words.next().and_then(|own| own.rsplit(':').next());
            let port = port.and_then(|port| u16::from_str_radix(port, 16).ok());
            words.nth(1) == Some(LISTENING) && port.is_some_and(|port| ports.contains(&port))
        })
    };
    !ports.is_empty()
        && ["/proc/net/tcp", "/proc/net/tcp6"].iter().any(|table| {
            match std::fs::read_to_string(table) {
                // A kernel without IPv6 has no such table.
                Err(error) => error.kind() != std::io::ErrorKind::NotFound,
                Ok(table) => any(table),
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_with_spaces_and_brackets_shifts_no_field() {
        let stat = Stat::parse("7 (tmux: a) b) S 42 7 7 0").unwrap();
        assert_eq!(stat.parent(), Some(42));
        assert_eq!(stat.field::<i32>(5), Some(7));
        assert_eq!(stat.field::<i32>(99), None);
    }

    #[test]
    fn the_line_above_this_process_holds_its_parent() {
        let me = std::process::id() as i32;
        let line: Vec<i32> = line_from(me).collect();
        assert_eq!(line[0], me);
        assert_eq!(line[1], std::os::unix::process::parent_id() as i32);
    }

    #[test]
    fn a_listening_port_is_told_from_a_closed_one() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        assert!(listens_on(&[port]));
        assert!(!listens_on(&[]));
        // A connection holds its own port, so no other program can listen there.
        let client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        assert!(!listens_on(&[client.local_addr().unwrap().port()]));
    }
}

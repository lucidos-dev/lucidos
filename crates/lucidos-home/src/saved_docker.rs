//! The Docker daemon that Lucidos itself uses, saved where no agent can write.
//!
//! Agents can write `~/.docker`, which names the daemon for the owner's own
//! `docker`. So Lucidos reads that once, and later only when the owner asks.

use std::io;
use std::path::{Path, PathBuf};

const FILE: &str = "docker-daemon";

/// Says that the workspaces' databases were ever in Docker.
const DATABASE_FILE: &str = "docker-holds-databases";

/// Records that Lucidos runs its databases in Docker.
pub fn note_databases() -> io::Result<()> {
    std::fs::write(crate::ensure_private_entry(DATABASE_FILE)?, "")
}

/// Whether Lucidos ran its databases in Docker. An unknown answer is a yes, since
/// the owner is then warned.
pub fn holds_databases() -> bool {
    crate::private_entry(DATABASE_FILE).is_some_and(|file| !matches!(file.try_exists(), Ok(false)))
}

/// An address as `DOCKER_HOST` spells it, with its TLS setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedDocker {
    pub host: String,
    pub tls: Option<SavedTls>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedTls {
    /// The folder of `ca.pem`, `cert.pem` and `key.pem`.
    pub folder: PathBuf,
    /// Whether the certificate of the daemon must be valid.
    pub verified: bool,
}

impl SavedDocker {
    /// `None` when nothing was saved yet.
    pub fn load() -> io::Result<Option<SavedDocker>> {
        match crate::private_entry(FILE) {
            Some(file) => Self::load_from(&file),
            None => Ok(None),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_to(&crate::ensure_private_entry(FILE)?)
    }

    fn load_from(file: &Path) -> io::Result<Option<SavedDocker>> {
        match std::fs::read_to_string(file) {
            Ok(text) => Self::parse(&text).map(Some).ok_or_else(|| {
                io::Error::other(format!(
                    "{} is damaged. Run `lucidos trust-program docker` in a terminal.",
                    file.display()
                ))
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn save_to(&self, file: &Path) -> io::Result<()> {
        let text = self.text().ok_or_else(|| {
            io::Error::other(format!("Lucidos cannot save the address {:?}", self.host))
        })?;
        let staged = file.with_extension(std::process::id().to_string());
        std::fs::write(&staged, text)?;
        std::fs::rename(&staged, file)
    }

    /// INVARIANT: The last line closes the file, so one cut short does not parse.
    fn text(&self) -> Option<String> {
        let tls = match &self.tls {
            Some(tls) => {
                let kind = if tls.verified { "verified" } else { "tls" };
                format!("{kind} {}", tls.folder.to_str()?)
            }
            None => "plain".to_string(),
        };
        let whole = !self.host.is_empty() && !self.host.contains('\n') && !tls.contains('\n');
        whole.then(|| format!("{}\n{tls}\nend\n", self.host))
    }

    fn parse(text: &str) -> Option<SavedDocker> {
        let mut lines = text.lines();
        let (host, tls, end) = (lines.next()?, lines.next()?, lines.next()?);
        if host.is_empty() || end != "end" || lines.next().is_some() {
            return None;
        }
        let tls = match tls.split_once(' ') {
            None if tls == "plain" => None,
            Some((kind @ ("verified" | "tls"), folder)) => Some(SavedTls {
                folder: folder.into(),
                verified: kind == "verified",
            }),
            _ => return None,
        };
        Some(SavedDocker {
            host: host.to_string(),
            tls,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(tls: Option<SavedTls>) -> SavedDocker {
        SavedDocker {
            host: "tcp://localhost:2376".into(),
            tls,
        }
    }

    #[test]
    fn a_saved_address_reads_back() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("docker-daemon");
        assert_eq!(SavedDocker::load_from(&file).unwrap(), None);
        let tls = |verified| SavedTls {
            folder: "/a folder/certs".into(),
            verified,
        };
        for saved in [with(None), with(Some(tls(true))), with(Some(tls(false)))] {
            saved.save_to(&file).unwrap();
            assert_eq!(SavedDocker::load_from(&file).unwrap(), Some(saved));
        }
    }

    #[test]
    fn a_file_cut_short_is_an_error_and_never_another_address() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("docker-daemon");
        let whole = with(None).text().unwrap();
        for length in 0..whole.len() - 1 {
            std::fs::write(&file, &whole[..length]).unwrap();
            assert!(SavedDocker::load_from(&file).is_err(), "{length}");
        }
    }

    /// `with_saved_docker` in scripts/lib/docker.sh reads the same file.
    #[test]
    fn the_launcher_reads_what_is_saved() {
        let folder = tempfile::tempdir().unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/lib/docker.sh");
        let seen = |saved: &SavedDocker| {
            saved.save_to(&folder.path().join(FILE)).unwrap();
            let show = "echo \"$DOCKER_HOST|$DOCKER_TLS_VERIFY|$DOCKER_TLS|$DOCKER_CERT_PATH\"";
            let out = std::process::Command::new("bash")
                .args([
                    "-c",
                    ". \"$0\"; show() { eval \"$1\"; }; with_saved_docker show \"$1\"",
                ])
                .args([script.as_os_str(), show.as_ref()])
                .env(crate::private::DIR_ENV, folder.path())
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        let tls = |verified| SavedTls {
            folder: "/a folder/certs".into(),
            verified,
        };
        let host = "tcp://localhost:2376";
        assert_eq!(seen(&with(None)), format!("{host}|||"));
        let verified = seen(&with(Some(tls(true))));
        assert_eq!(verified, format!("{host}|1||/a folder/certs"));
        let unverified = seen(&with(Some(tls(false))));
        assert_eq!(unverified, format!("{host}||1|/a folder/certs"));
    }

    #[test]
    fn an_address_with_a_line_break_is_not_saved() {
        let folder = tempfile::tempdir().unwrap();
        let mut two = with(None);
        two.host.push_str("\nplain");
        assert!(two.save_to(&folder.path().join("docker-daemon")).is_err());
    }
}

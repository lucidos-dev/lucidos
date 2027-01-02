//! Reading `origin` without the checkout: the store fetches from the address
//! the owner confirmed, with its own git and ssh settings.

use std::ffi::OsString;
use std::io::Write;

use serde::{Deserialize, Serialize};

use crate::git::{failed, Call, NETWORK};
use crate::record::OwnPush;
use crate::{is_object_id, SourceStore, StoreError};

mod address;
mod bridge;
mod private;
mod retry;
mod signed_in;

#[cfg(any(test, feature = "test-support"))]
pub(crate) use signed_in::TEST_CA;

const ORIGIN_REF: &str = "refs/lucidos/origin-main";
const QUEUE_REFS: &str = "refs/lucidos/queue";
const QUEUE_PROOFS: &str = "refs/lucidos/queue-proof";
const PUSHED_OVER: &str = "refs/lucidos/pushed-over";
const SSH_DIR: &str = "ssh";
const KNOWN_HOSTS: &str = "known_hosts";
const NEW_KNOWN_HOSTS: &str = "known_hosts.new";

/// Read from the engine's own environment. A proxy cannot break TLS or an ssh
/// host key, and `SSH_AUTH_SOCK` only offers keys.
const PASSED_ON: [&str; 7] = [
    "https_proxy",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
    "SSH_AUTH_SOCK",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmedOrigin {
    pub url: String,
    /// Whether a fetch from the address ever worked. The owner is not asked
    /// again for one that did not, and the next launch tries it again.
    #[serde(default)]
    pub reached: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Https,
    Ssh,
    #[cfg(any(test, feature = "test-support"))]
    File,
}

impl Transport {
    /// `Err` names why the address proves nothing. Plain http and `git://` name
    /// no server for certain, and an agent can write a local folder.
    fn of(url: &str) -> Result<Self, String> {
        if url.starts_with("https://") {
            return Ok(Self::Https);
        }
        if url.starts_with("ssh://") || is_scp_address(url) {
            return Ok(Self::Ssh);
        }
        #[cfg(any(test, feature = "test-support"))]
        if url.starts_with('/') {
            return Ok(Self::File);
        }
        Err("Lucidos can only check an origin over https or ssh".into())
    }

    fn protocol(self) -> &'static str {
        match self {
            Self::Https => "https",
            Self::Ssh => "ssh",
            #[cfg(any(test, feature = "test-support"))]
            Self::File => "file",
        }
    }
}

/// Keeps what origin had before the push of `to` from git's cleanup.
fn pushed_over(to: &str) -> String {
    format!("{PUSHED_OVER}/{to}")
}

/// `user@host:path`: a colon before any slash, and no scheme or helper.
fn is_scp_address(url: &str) -> bool {
    let Some((host, path)) = url.split_once(':') else {
        return false;
    };
    !host.is_empty()
        && !host.starts_with('-')
        && !host.contains('/')
        && !path.starts_with(':')
        && !path.starts_with("//")
}

fn fetch_config(protocol: &str) -> [String; 3] {
    [
        format!("protocol.{protocol}.allow=always"),
        "credential.helper=".into(),
        "fetch.fsckObjects=true".into(),
    ]
}

fn fetch_args<'a>(url: &'a str, refspec: &'a str) -> [&'a str; 9] {
    [
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        "--no-recurse-submodules",
        "--no-auto-maintenance",
        "--end-of-options",
        url,
        refspec,
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostKey {
    /// The owner confirms the address now, so the key it answers with counts.
    Record,
    MustMatch,
}

impl SourceStore {
    /// Follow the address from now on. The caller has shown it to the owner. An
    /// error means that it does not answer yet, and its commits wait meanwhile.
    pub async fn confirm_origin(&self, url: &str) -> Result<(), StoreError> {
        let fetched = self.fetch_first(url).await;
        self.follow_origin(url, fetched.is_ok()).await?;
        fetched.map(drop)
    }

    pub(crate) async fn follow_origin(&self, url: &str, reached: bool) -> Result<(), StoreError> {
        self.edit_record(|record| {
            record.origin = Some(ConfirmedOrigin {
                url: url.into(),
                reached,
            });
        })
        .await
    }

    /// `main` at an address the owner has just accepted.
    pub(crate) async fn fetch_first(&self, url: &str) -> Result<String, StoreError> {
        let ssh = self.root().join(SSH_DIR);
        let new_key = ssh.join(NEW_KNOWN_HOSTS);
        if new_key.try_exists()? {
            std::fs::remove_file(&new_key)?;
        }
        let main = self
            .fetch(url, "refs/heads/main", ORIGIN_REF, HostKey::Record)
            .await?;
        if new_key.try_exists()? {
            std::fs::rename(&new_key, ssh.join(KNOWN_HOSTS))?;
        }
        Ok(main)
    }

    /// `main` as the confirmed address has it now.
    pub(crate) async fn fetch_origin_main(
        &self,
        origin: &ConfirmedOrigin,
    ) -> Result<String, StoreError> {
        self.fetch(
            &origin.url,
            "refs/heads/main",
            ORIGIN_REF,
            HostKey::MustMatch,
        )
        .await
    }

    /// Record that this host is about to push `to` to origin's `main`.
    ///
    /// INVARIANT: Call it before the push. Origin has `to` afterwards, and could
    /// no longer tell what it had without this host.
    pub async fn announce_push(&self, to: &str) -> Result<(), StoreError> {
        if !is_object_id(to) {
            return Err(StoreError::Unavailable(format!("{to} is no commit id")));
        }
        let record = self.record()?;
        if record.trusted_main == to || record.pushes.iter().any(|known| known.to == to) {
            return Ok(());
        }
        let (before, origin_url) = match &record.origin {
            Some(origin) => {
                let before = self
                    .fetch(
                        &origin.url,
                        "refs/heads/main",
                        &pushed_over(to),
                        HostKey::MustMatch,
                    )
                    .await
                    .ok();
                let origin_url = before.as_ref().map(|_| origin.url.clone());
                (before, origin_url)
            }
            None => (None, None),
        };
        let push = OwnPush {
            before,
            to: to.to_string(),
            origin: origin_url,
        };
        self.edit_record(|record| {
            if !record.pushes.iter().any(|known| known.to == push.to) {
                record.pushes.push(push);
            }
        })
        .await
    }

    pub(crate) async fn forget_push(&self, push: &OwnPush) -> Result<(), StoreError> {
        self.git_text(&["update-ref", "-d", &pushed_over(&push.to)])
            .await
            .map(drop)
    }

    /// Whether the confirmed origin queues this snapshot for the change. Another
    /// host accepted that Apply, and origin is the only witness of it here.
    pub async fn origin_queues(&self, change_id: &str, snapshot: &str) -> Result<bool, StoreError> {
        let plain = change_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        let Some(origin) = self.record()?.origin.filter(|_| plain) else {
            return Ok(false);
        };
        let proof = format!("{QUEUE_PROOFS}/{change_id}");
        let queued = self
            .fetch(
                &origin.url,
                &format!("{QUEUE_REFS}/{change_id}"),
                &proof,
                HostKey::MustMatch,
            )
            .await?;
        self.git_text(&["update-ref", "-d", &proof]).await?;
        Ok(queued == snapshot)
    }

    /// Fetch one ref and return the commit it names.
    async fn fetch(
        &self,
        url: &str,
        theirs: &str,
        ours: &str,
        host_key: HostKey,
    ) -> Result<String, StoreError> {
        let transport = Transport::of(url).map_err(StoreError::Unavailable)?;
        let config = fetch_config(transport.protocol());
        let mut envs: Vec<(&str, OsString)> = PASSED_ON
            .into_iter()
            .filter_map(|name| Some((name, std::env::var_os(name)?)))
            .collect();
        if transport == Transport::Ssh {
            envs.push(("GIT_SSH_COMMAND", self.ssh_command(host_key)?.into()));
            envs.push(("GIT_SSH_VARIANT", "ssh".into()));
        }
        let refspec = format!("+{theirs}:{ours}");
        let call = Call {
            config: &config,
            envs: &envs,
            timeout: Some(NETWORK),
            ..Call::default()
        };
        let out = self.git_call(&fetch_args(url, &refspec), call).await?;
        if !out.status.success() {
            if transport == Transport::Https && host_key == HostKey::MustMatch {
                if let Some(result) = self.private_fetch(url, theirs, ours).await {
                    return result;
                }
            }
            return Err(failed("fetch", &out));
        }
        self.fetched_commit(ours).await
    }

    async fn fetched_commit(&self, ours: &str) -> Result<String, StoreError> {
        self.git_text(&["rev-parse", "--verify", &format!("{ours}^{{commit}}")])
            .await
    }

    /// INVARIANT: `-F` replaces the owner's and the system's ssh settings. An
    /// agent can write a `ProxyCommand` into `~/.ssh/config`.
    fn ssh_command(&self, host_key: HostKey) -> Result<String, StoreError> {
        let dir = self.root().join(SSH_DIR);
        std::fs::create_dir_all(&dir)?;
        let (name, known_hosts, checking) = match host_key {
            HostKey::Record => ("config.new", NEW_KNOWN_HOSTS, "accept-new"),
            HostKey::MustMatch => ("config", KNOWN_HOSTS, "yes"),
        };
        let known_hosts = dir.join(known_hosts);
        let known_hosts = known_hosts.to_string_lossy().replace('%', "%%");
        let settings = format!(
            "Host *\n  UserKnownHostsFile \"{known_hosts}\"\n  GlobalKnownHostsFile /dev/null\n  \
             StrictHostKeyChecking {checking}\n  UpdateHostKeys no\n  BatchMode yes\n  \
             ConnectTimeout 20\n"
        );
        let mut staged = tempfile::NamedTempFile::new_in(&dir)?;
        staged.write_all(settings.as_bytes())?;
        let config = dir.join(name);
        staged.persist(&config).map_err(|e| e.error)?;
        let quoted = config.to_string_lossy().replace('\'', r"'\''");
        Ok(format!("/usr/bin/ssh -F '{quoted}'"))
    }
}

#[cfg(test)]
mod address_tests {
    use super::*;

    #[test]
    fn only_an_address_that_names_its_server_for_certain_is_followed() {
        for (url, transport) in [
            ("https://example.com/org/repo.git", Transport::Https),
            ("git@example.com:org/repo.git", Transport::Ssh),
            ("example.com:repo.git", Transport::Ssh),
            ("ssh://git@example.com:2222/repo.git", Transport::Ssh),
        ] {
            assert_eq!(Transport::of(url), Ok(transport), "{url}");
        }
        for url in [
            "http://example.com/repo.git",
            "git://example.com/repo.git",
            "file:///srv/repo.git",
            "ext::sh -c planted",
            "-oProxyCommand=planted:repo",
            "../repo.git",
            "",
        ] {
            assert!(Transport::of(url).is_err(), "{url}");
        }
    }

    /// `ssh -G` prints the settings it would use, and starts nothing.
    #[test]
    fn a_planted_ssh_proxy_command_is_never_read() {
        let stores = tempfile::tempdir().unwrap();
        let root = stores.path().join("it's 100% here");
        std::fs::create_dir(&root).unwrap();
        let store = SourceStore { root };
        let command = store.ssh_command(HostKey::MustMatch).unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("{command} -G example.com")])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let settings = String::from_utf8_lossy(&out.stdout).to_lowercase();
        assert!(
            !settings
                .lines()
                .any(|line| line.starts_with("proxycommand ")),
            "{settings}"
        );
        for expected in ["stricthostkeychecking true", "batchmode yes", "known_hosts"] {
            assert!(settings.contains(expected), "no {expected} in {settings}");
        }
        assert!(command.contains(" -F "), "only -F skips ~/.ssh/config");
    }
}

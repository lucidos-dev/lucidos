//! Reading a private HTTPS origin with the credential of the workspace that
//! asks, once an anonymous fetch failed.

use std::process::Stdio;
use std::time::Instant;

use super::address::HttpsAddress;
use super::bridge::Bridge;
use super::retry::{slot, Outcome};
use super::signed_in::{Answer, OriginClient};
use super::{fetch_args, fetch_config, ORIGIN_REF};
use crate::git::{Call, NETWORK};
use crate::{AccessCheck, AccessFinding, SourceStore, StoreError};

/// Kills Git's transport helper too when the fetch is dropped.
struct FetchGroup(tokio::process::Child);

impl Drop for FetchGroup {
    fn drop(&mut self) {
        // `id` is `None` once reaped, so the group still belongs to this child.
        if let Some(pid) = self.0.id() {
            // SAFETY: this child started its own group and has not been reaped.
            unsafe {
                libc::killpg(pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

impl SourceStore {
    /// Whether these credentials open the confirmed origin. It always asks, and
    /// it sends nothing when `shown` is no longer the confirmed address.
    pub async fn check_access(
        &self,
        shown: &str,
        forms: &[(String, String)],
    ) -> Result<AccessCheck, StoreError> {
        let confirmed = self.record()?.origin;
        if confirmed.is_none_or(|origin| origin.url != shown) {
            return Ok(AccessCheck::AddressChanged);
        }
        let address = HttpsAddress::parse(shown).ok_or_else(|| {
            StoreError::Unavailable("a credential cannot open this origin address".into())
        })?;
        let origin = OriginClient::new(self, address)?;
        if origin.ask(None).await != Answer::AsksToSignIn {
            return Ok(AccessCheck::Unreachable);
        }
        if self
            .record()?
            .origin
            .is_none_or(|origin| origin.url != shown)
        {
            return Ok(AccessCheck::AddressChanged);
        }
        Ok(match origin.sign_in(forms).await {
            Ok(_) => AccessCheck::Works,
            Err(Some(finding)) => AccessCheck::Denied(finding),
            Err(None) => AccessCheck::Unreachable,
        })
    }

    /// `None` when no workspace asks, or the origin did not ask to sign in. The
    /// anonymous failure then stands.
    pub(super) async fn private_fetch(
        &self,
        url: &str,
        theirs: &str,
        ours: &str,
    ) -> Option<Result<String, StoreError>> {
        let address = HttpsAddress::parse(url)?;
        let started = Instant::now();
        let credential = self.access()?.resolve(url).await;
        let forms = credential.as_ref().map(|c| c.forms.as_slice());
        let read = self.read_signed_in(url, address, forms, theirs, ours);
        let outcome = if ours == ORIGIN_REF {
            let revision = credential.as_ref().map(|c| c.revision.clone());
            let state = slot((self.root().to_owned(), url.to_owned(), revision))?;
            let mut state = state.lock().await;
            match state.reusable(started) {
                Some(known) => known,
                None => {
                    let outcome = read.await;
                    state.finish(Instant::now(), outcome.clone());
                    outcome
                }
            }
        } else {
            read.await
        };
        match outcome {
            Outcome::Tip(tip) => Some(Ok(tip)),
            Outcome::Denied(finding) => Some(Err(StoreError::NoAccess(finding))),
            Outcome::Unanswered => None,
            Outcome::FetchFailed => Some(Err(StoreError::Unavailable(
                "the HTTPS origin accepted the credential, but the fetch failed".into(),
            ))),
        }
    }

    async fn read_signed_in(
        &self,
        url: &str,
        address: HttpsAddress,
        forms: Option<&[(String, String)]>,
        theirs: &str,
        ours: &str,
    ) -> Outcome {
        let Ok(origin) = OriginClient::new(self, address) else {
            return Outcome::Unanswered;
        };
        // INVARIANT: The secret goes only to an origin that asks for one.
        if origin.ask(None).await != Answer::AsksToSignIn {
            return Outcome::Unanswered;
        }
        let Some(forms) = forms else {
            return Outcome::Denied(AccessFinding::Missing);
        };
        let authorization = match origin.sign_in(forms).await {
            Ok(authorization) => authorization,
            Err(Some(finding)) => return Outcome::Denied(finding),
            Err(None) => return Outcome::Unanswered,
        };
        let Ok(bridge) = Bridge::open(origin, authorization).await else {
            return Outcome::FetchFailed;
        };
        let fetch = self.bridged_fetch(bridge, url, theirs, ours);
        if !matches!(tokio::time::timeout(NETWORK, fetch).await, Ok(Ok(true))) {
            return Outcome::FetchFailed;
        }
        match self.fetched_commit(ours).await {
            Ok(tip) => Outcome::Tip(tip),
            Err(_) => Outcome::FetchFailed,
        }
    }

    async fn bridged_fetch(
        &self,
        bridge: Bridge,
        url: &str,
        theirs: &str,
        ours: &str,
    ) -> std::io::Result<bool> {
        let settings = bridge.settings(self, url)?;
        let refspec = format!("+{theirs}:{ours}");
        // INVARIANT: No proxy variable is passed on. The bridge is on loopback.
        let envs = [("GIT_CONFIG_GLOBAL", settings.path().into())];
        let call = Call {
            config: &fetch_config("http"),
            envs: &envs,
            ..Call::default()
        };
        let args = fetch_args(url, &refspec);
        #[cfg(test)]
        let probe = crate::tests::fetch_git();
        #[cfg(not(test))]
        let probe = None;
        let mut command = match probe {
            Some(git) => self.git_command_from(git, &args, &call),
            None => self.git_command("git", &args, &call)?,
        };
        command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut git = FetchGroup(command.spawn()?);
        tokio::select! {
            status = git.0.wait() => Ok(status?.success()),
            never = bridge.serve() => match never {},
        }
    }
}

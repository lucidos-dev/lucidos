use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::engine::managed_binary::{fetch_bounded_metadata, InstallError, MAX_DOWNLOAD_BYTES};

pub const SCHEMA: u32 = 1;
pub(super) const FEED_URL: &str = "https://updates.lucidos.dev/coding-agents/verdicts.json";
pub(super) const SIGNATURE_URL: &str =
    "https://updates.lucidos.dev/coding-agents/verdicts.json.minisig";
pub(super) const MAX_FEED_BYTES: u64 = 1024 * 1024;
pub(super) const MAX_SIGNATURE_BYTES: u64 = 4 * 1024;

/// Fetch the published document and detached signature, without verifying either.
pub async fn fetch_published() -> Result<(Vec<u8>, Vec<u8>), InstallError> {
    tokio::try_join!(
        fetch_bounded_metadata(FEED_URL, MAX_FEED_BYTES, false),
        fetch_bounded_metadata(SIGNATURE_URL, MAX_SIGNATURE_BYTES, false),
    )
}

const TRUSTED_KEYS: &[&str] = &["RWTDl2etHbbAC0jQjT8jPyc/aH4LDu+HeJgh8v+xK+sFYtNlsGHTGOg0"];

pub const fn has_trusted_keys() -> bool {
    !TRUSTED_KEYS.is_empty()
}

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Feed {
    pub schema: u32,
    pub serial: u64,
    pub issued_at: DateTime<Utc>,
    pub agents: BTreeMap<String, AgentVerdicts>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentVerdicts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_upstream: Option<Version>,
    pub verified: Vec<Verdict>,
    pub withdrawn: Vec<Withdrawal>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Verdict {
    pub version: Version,
    pub protocol_revision: u32,
    pub artifacts: BTreeMap<String, ArtifactDigest>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactDigest {
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Withdrawal {
    pub version: Version,
    pub reason: String,
}

#[derive(Debug)]
pub enum VerifyError {
    UntrustedKey,
    Invalid(Error),
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UntrustedKey => {
                f.write_str("verdict feed signature does not match a trusted key")
            }
            Self::Invalid(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for VerifyError {}

#[derive(Debug)]
pub struct VerifiedFeed(Feed);

impl VerifiedFeed {
    pub fn verify(bytes: &[u8], signature: &str) -> Result<Self, VerifyError> {
        verify_with_keys(bytes, signature, TRUSTED_KEYS)
    }

    pub fn feed(&self) -> &Feed {
        &self.0
    }

    pub fn expected_artifact(
        &self,
        agent: &str,
        version: &Version,
        protocol_revision: u32,
        platform: &str,
    ) -> Option<&ArtifactDigest> {
        let verdicts = self.0.agents.get(agent)?;
        if verdicts.withdrawal(version).is_some() {
            return None;
        }
        verdicts
            .verified
            .iter()
            .find(|entry| &entry.version == version && entry.protocol_revision <= protocol_revision)
            .and_then(|entry| entry.artifacts.get(platform))
    }

    pub fn check_successor(&self, cached: &Self) -> Result<(), Error> {
        self.check_successor_feed(&cached.0)
    }

    pub(super) fn check_successor_feed(&self, cached: &Feed) -> Result<(), Error> {
        if self.0.serial < cached.serial {
            return Err("verdict feed serial is older than the cached serial".into());
        }
        if self.0.serial == cached.serial && self.0 != *cached {
            return Err("verdict feeds at the same serial disagree".into());
        }
        Ok(())
    }
}

/// Parse and validate a feed without establishing trust in its provenance.
pub fn parse_unverified(bytes: &[u8]) -> Result<Feed, Error> {
    parse(bytes)
}

fn verify_with_keys(
    bytes: &[u8],
    signature: &str,
    keys: &[&str],
) -> Result<VerifiedFeed, VerifyError> {
    let signature =
        Signature::decode(signature).map_err(|error| VerifyError::Invalid(error.into()))?;
    let mut matched_key_failed = false;
    for key in keys {
        let public_key =
            PublicKey::from_base64(key).map_err(|error| VerifyError::Invalid(error.into()))?;
        match public_key.verify(bytes, &signature, false) {
            Ok(()) => return parse(bytes).map(VerifiedFeed).map_err(VerifyError::Invalid),
            Err(minisign_verify::Error::UnexpectedKeyId) => {}
            Err(_) => matched_key_failed = true,
        }
    }
    if matched_key_failed {
        Err(VerifyError::Invalid(
            "verdict feed signature verification failed for a trusted key".into(),
        ))
    } else {
        Err(VerifyError::UntrustedKey)
    }
}

fn parse(bytes: &[u8]) -> Result<Feed, Error> {
    let feed: Feed = serde_json::from_slice(bytes)?;
    if feed.schema != SCHEMA || feed.serial == 0 {
        return Err("unknown verdict feed schema or invalid serial".into());
    }
    for verdicts in feed.agents.values() {
        let mut verified = BTreeSet::new();
        for verdict in &verdicts.verified {
            if verdict.protocol_revision == 0 || !verified.insert(&verdict.version) {
                return Err("invalid or duplicate verified version".into());
            }
            if verdict.artifacts.is_empty() {
                return Err("verified version must include per-platform artifact digests".into());
            }
            for (target, digest) in &verdict.artifacts {
                if target.is_empty() || target.trim() != target {
                    return Err("invalid artifact platform key".into());
                }
                if !is_valid_sha256(&digest.sha256) {
                    return Err("invalid artifact SHA-256 digest".into());
                }
                if !(1..=MAX_DOWNLOAD_BYTES).contains(&digest.size_bytes) {
                    return Err("artifact size is outside the supported range".into());
                }
            }
        }
        let mut withdrawn = BTreeSet::new();
        for withdrawal in &verdicts.withdrawn {
            if withdrawal.reason.trim().is_empty() || !withdrawn.insert(&withdrawal.version) {
                return Err("invalid or duplicate withdrawn version".into());
            }
        }
    }
    Ok(feed)
}

pub fn is_valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HoldReason {
    NotVerified,
    NeedsNewerLucidos,
    Withdrawn,
    VerdictsUnavailable,
}

#[derive(Debug, Default)]
pub struct Target<'a> {
    pub version: Option<&'a Version>,
    pub sha256: Option<&'a str>,
    pub size_bytes: Option<u64>,
    pub skipped: bool,
    pub hold: Option<(&'a Version, HoldReason)>,
    pub withdrawal: Option<&'a str>,
}

impl AgentVerdicts {
    pub(super) fn withdrawal(&self, version: &Version) -> Option<&str> {
        self.withdrawn
            .iter()
            .find(|entry| &entry.version == version)
            .map(|entry| entry.reason.as_str())
    }

    fn hold_reason(
        &self,
        version: &Version,
        protocol_revision: u32,
        platform: &str,
    ) -> Option<HoldReason> {
        if self.withdrawal(version).is_some() {
            return Some(HoldReason::Withdrawn);
        }
        match self.verified.iter().find(|entry| &entry.version == version) {
            Some(entry) if entry.protocol_revision > protocol_revision => {
                Some(HoldReason::NeedsNewerLucidos)
            }
            Some(entry) if entry.artifacts.contains_key(platform) => None,
            Some(_) | None => Some(HoldReason::NotVerified),
        }
    }
}

pub fn target<'a>(
    agent: &str,
    installed: Option<&'a Version>,
    latest: Option<&'a Version>,
    protocol_revision: u32,
    platform: &str,
    skipped: Option<&Version>,
    feed: Option<&'a VerifiedFeed>,
) -> Target<'a> {
    let newer = |version: &Version| installed.is_none_or(|old| version.cmp_precedence(old).is_gt());
    let latest_update = latest.filter(|version| newer(version));
    let Some(feed) = feed else {
        return Target {
            hold: latest_update.map(|version| (version, HoldReason::VerdictsUnavailable)),
            ..Target::default()
        };
    };
    let Some(verdicts) = feed.0.agents.get(agent) else {
        return Target {
            hold: latest_update.map(|version| (version, HoldReason::NotVerified)),
            ..Target::default()
        };
    };
    let latest_update = latest
        .or(verdicts.latest_upstream.as_ref())
        .filter(|version| newer(version));
    let withdrawal = installed.and_then(|version| verdicts.withdrawal(version));
    let selected = verdicts
        .verified
        .iter()
        .filter(|entry| entry.protocol_revision <= protocol_revision)
        .filter_map(|entry| {
            entry
                .artifacts
                .get(platform)
                .map(|digest| (&entry.version, digest))
        })
        .filter(|(version, _)| withdrawal.is_some() || newer(version))
        .filter(|(version, _)| latest.is_none_or(|latest| !version.cmp_precedence(latest).is_gt()))
        .filter(|(version, _)| verdicts.withdrawal(version).is_none())
        .max_by(|(a, _), (b, _)| a.cmp(b));
    let version = selected.map(|(version, _)| version);
    let hold = if withdrawal.is_some() {
        installed.map(|version| (version, HoldReason::Withdrawn))
    } else {
        latest_update.and_then(|version| {
            verdicts
                .hold_reason(version, protocol_revision, platform)
                .map(|reason| (version, reason))
        })
    };
    Target {
        version,
        sha256: selected.map(|(_, digest)| digest.sha256.as_str()),
        size_bytes: selected.map(|(_, digest)| digest.size_bytes),
        skipped: withdrawal.is_none() && version.is_some() && version == skipped,
        hold,
        withdrawal,
    }
}

#[cfg(test)]
pub(super) fn verify_fixture(bytes: &[u8], signature: &str) -> Result<VerifiedFeed, VerifyError> {
    verify_with_keys(
        bytes,
        signature,
        &[include_str!("verdicts/fixtures/updates.pub").trim()],
    )
}

#[cfg(test)]
pub(super) fn verify_test_feed(
    bytes: &[u8],
    _signature: &str,
) -> Result<VerifiedFeed, VerifyError> {
    parse(bytes).map(VerifiedFeed).map_err(VerifyError::Invalid)
}

#[cfg(test)]
mod tests;

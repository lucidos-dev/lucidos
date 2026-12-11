use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::verdicts::{
    has_trusted_keys, parse_unverified, Feed, VerifiedFeed, VerifyError, FEED_URL, SIGNATURE_URL,
};
use crate::engine::managed_binary::{
    fetch_bounded_metadata, lock_named_wait, InstallError, RootLock,
};

const MAX_FEED_BYTES: u64 = 1024 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 4 * 1024;
// JSON string escaping takes at most six bytes per input byte.
const MAX_ENVELOPE_BYTES: u64 = 6 * (MAX_FEED_BYTES + MAX_SIGNATURE_BYTES) + 128;
const PUBLISH_LOCK: &str = ".publish.lock";

pub(super) type Verify = fn(&[u8], &str) -> Result<VerifiedFeed, VerifyError>;

#[derive(Clone, Copy)]
pub(super) struct VerdictSource<'a> {
    home: &'a Path,
    feed_url: &'a str,
    signature_url: &'a str,
    verify: Verify,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Envelope {
    document: String,
    signature: String,
}

impl<'a> VerdictSource<'a> {
    pub(super) fn production(home: &'a Path) -> Option<Self> {
        // INVARIANT: The upstream rollout path ends when a release trusts the live feed.
        // See docs/temporary-measures.md#upstream-fallback-before-verdict-key-rollout.
        has_trusted_keys().then_some(Self {
            home,
            feed_url: FEED_URL,
            signature_url: SIGNATURE_URL,
            verify: VerifiedFeed::verify,
        })
    }

    #[cfg(test)]
    pub(super) fn fixture(
        home: &'a Path,
        feed_url: &'a str,
        signature_url: &'a str,
        verify: Verify,
    ) -> Self {
        Self {
            home,
            feed_url,
            signature_url,
            verify,
        }
    }

    pub(super) async fn refresh(self) -> Result<VerifiedFeed, InstallError> {
        let (document, signature) = tokio::try_join!(
            fetch_bounded_metadata(self.feed_url, MAX_FEED_BYTES, false),
            fetch_bounded_metadata(self.signature_url, MAX_SIGNATURE_BYTES, false),
        )?;
        let envelope = Envelope {
            document: String::from_utf8(document).map_err(feed_error)?,
            signature: String::from_utf8(signature).map_err(feed_error)?,
        };
        let home = self.home.to_path_buf();
        tokio::task::spawn_blocking(move || publish(&home, self.verify, envelope))
            .await
            .map_err(feed_error)?
    }

    pub(super) fn home(self) -> &'a Path {
        self.home
    }

    pub(super) fn verify_fn(self) -> Verify {
        self.verify
    }

    pub(super) fn cached(self) -> Result<Option<VerifiedFeed>, InstallError> {
        read_verified(self.home, self.verify)
    }
}

pub(super) fn lock_publish(home: &Path) -> Result<RootLock, InstallError> {
    let dir = lucidos_home::coding_agent_verdicts_dir_in(home);
    lock_named_wait(&dir, PUBLISH_LOCK).map_err(feed_error)
}

pub(super) fn read_verified(
    home: &Path,
    verify: Verify,
) -> Result<Option<VerifiedFeed>, InstallError> {
    match read_cached(home, verify)? {
        None => Ok(None),
        Some(CachedEnvelope::Trusted(_, feed)) => Ok(Some(feed)),
        Some(CachedEnvelope::RetiredKey { .. }) => Err(feed_error(VerifyError::UntrustedKey)),
    }
}

fn feed_error(error: impl std::fmt::Display) -> InstallError {
    InstallError::Metadata(format!("signed verdict feed: {error}"))
}

enum CachedEnvelope {
    Trusted(Envelope, VerifiedFeed),
    RetiredKey { envelope: Envelope, feed: Feed },
}

fn read_cached(home: &Path, verify: Verify) -> Result<Option<CachedEnvelope>, InstallError> {
    let path = lucidos_home::coding_agent_verdicts_path_in(home);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(feed_error("cached envelope is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(feed_error(error)),
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(feed_error)?
        .take(MAX_ENVELOPE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(feed_error)?;
    if bytes.len() as u64 > MAX_ENVELOPE_BYTES {
        return Err(feed_error("cached envelope exceeds the size limit"));
    }
    let envelope: Envelope = serde_json::from_slice(&bytes).map_err(feed_error)?;
    if envelope.document.len() as u64 > MAX_FEED_BYTES
        || envelope.signature.len() as u64 > MAX_SIGNATURE_BYTES
    {
        return Err(feed_error("cached envelope exceeds the size limit"));
    }
    match verify(envelope.document.as_bytes(), &envelope.signature) {
        Ok(feed) => Ok(Some(CachedEnvelope::Trusted(envelope, feed))),
        Err(VerifyError::UntrustedKey) => {
            let feed = parse_unverified(envelope.document.as_bytes()).map_err(feed_error)?;
            Ok(Some(CachedEnvelope::RetiredKey { envelope, feed }))
        }
        Err(VerifyError::Invalid(error)) => Err(feed_error(error)),
    }
}

fn publish(home: &Path, verify: Verify, envelope: Envelope) -> Result<VerifiedFeed, InstallError> {
    let feed = verify(envelope.document.as_bytes(), &envelope.signature).map_err(feed_error)?;
    let dir = lucidos_home::coding_agent_verdicts_dir_in(home);
    // INVARIANT: Only disk work runs under this lock. Concurrent installs wait instead of failing busy.
    let _lock = lock_publish(home)?;
    match read_cached(home, verify)? {
        Some(CachedEnvelope::Trusted(existing, cached)) => {
            feed.check_successor(&cached).map_err(feed_error)?;
            if feed.feed().serial == cached.feed().serial && envelope.document != existing.document
            {
                return Err(feed_error("verdict documents at the same serial disagree"));
            }
            if envelope == existing {
                return Ok(feed);
            }
        }
        Some(CachedEnvelope::RetiredKey {
            envelope: existing,
            feed: cached,
        }) => {
            feed.check_successor_feed(&cached).map_err(feed_error)?;
            if feed.feed().serial == cached.serial && envelope.document != existing.document {
                return Err(feed_error("verdict documents at the same serial disagree"));
            }
        }
        None => {}
    }
    let mut file = tempfile::NamedTempFile::new_in(&dir).map_err(feed_error)?;
    file.write_all(&serde_json::to_vec(&envelope).map_err(feed_error)?)
        .map_err(feed_error)?;
    file.as_file().sync_all().map_err(feed_error)?;
    file.persist(lucidos_home::coding_agent_verdicts_path_in(home))
        .map_err(feed_error)?;
    File::open(&dir)
        .and_then(|dir| dir.sync_all())
        .map_err(feed_error)?;
    File::open(home)
        .and_then(|home| home.sync_all())
        .map_err(feed_error)?;
    Ok(feed)
}

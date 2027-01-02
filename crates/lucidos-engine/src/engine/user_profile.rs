//! INVARIANT: The engine's hot copy of `artifacts/user_profile.md`.
//!
//! Every chat turn renders the profile into its context and memory extraction
//! reads it, both from memory rather than from disk, so a writer that updates
//! the file without updating this cache serves a stale profile (usually the
//! empty one the section is omitted for) until the engine restarts. That was
//! real: the data API's write route refreshed nothing, so an app writing
//! through the SDK, a trigger script, or `lucidos data write` landed a profile
//! the running engine never saw.
//!
//! The rule is that every route which lands text at that exact path calls one
//! of the three methods below, which is why the path rule and the stored value
//! live in one type rather than at each call site. Today that is the data API's
//! PUT / DELETE / edit routes (so also `lucidos data write` and the SDK), the
//! `write_file` / `edit_file` / `copy_file` / `delete_file` tools, `run_python`'s
//! staged output, and `fetch_url`'s `output_path`.
//!
//! It cannot be pushed down into `ArtifactManager`, the shared `data/` store,
//! for two reasons: it is built from a workspace path alone with no route back
//! to the engine, and it is not the only sink anyway, since the file tools
//! write with `std::fs` plus `commit_file_change` and never touch it.

use std::path::Path;
use tokio::sync::RwLock;

/// INVARIANT: The one artifact the engine keeps a live in-memory copy of, relative to
/// `data/artifacts/`.
///
/// The match against it is EXACT at every call site: `imported/user_profile.md`
/// is a different artifact (an imported copy of somebody else's profile, say)
/// and a suffix match would let it overwrite the real one.
#[doc(hidden)]
pub const USER_PROFILE_ARTIFACT: &str = "user_profile.md";

pub struct UserProfileCache {
    content: RwLock<String>,
}

impl UserProfileCache {
    pub fn load_from_workspace(workspace_path: &Path) -> Self {
        let content = read_from_disk(workspace_path);
        if !content.is_empty() {
            log_legacy!("[Memory] Loaded user profile ({} chars)", content.len());
        }
        Self {
            content: RwLock::new(content),
        }
    }

    pub async fn snapshot(&self) -> String {
        self.content.read().await.clone()
    }

    /// INVARIANT: Apply an artifact write that has LANDED. `artifact_path` is relative to
    /// `data/artifacts/`; anything but the profile is a no-op.
    ///
    /// **When to call it: after the write and commit succeeded, and before any
    /// fallible announcement.** After, because a failed write must not publish
    /// content that never hit disk. Before the emit, because the cache tracks
    /// the file and not the bus: an `emit(...).await?` that trips on a
    /// transient pool timeout would otherwise carry the refresh out of the
    /// function with it, leaving exactly the stale profile this type exists to
    /// prevent.
    pub async fn artifact_written(&self, artifact_path: &str, content: &[u8]) {
        if artifact_path != USER_PROFILE_ARTIFACT {
            return;
        }
        // INVARIANT: Stored verbatim, the same raw bytes that landed on disk: the section
        // renderer takes the file as-is, so trimming or normalising here would
        // make the running engine disagree with a restarted one. Non-UTF-8
        // content stores as empty for that same reason, since that is what
        // `load_from_workspace`'s `read_to_string` would yield next boot.
        let text = std::str::from_utf8(content).unwrap_or_default();
        *self.content.write().await = text.to_string();
    }

    pub async fn artifact_written_on_disk(&self, workspace_path: &Path, artifact_path: &str) {
        if artifact_path != USER_PROFILE_ARTIFACT {
            return;
        }
        *self.content.write().await = read_from_disk(workspace_path);
    }

    pub async fn artifact_deleted(&self, artifact_path: &str) {
        if artifact_path != USER_PROFILE_ARTIFACT {
            return;
        }
        self.content.write().await.clear();
    }
}

fn read_from_disk(workspace_path: &Path) -> String {
    let path = workspace_path
        .join(crate::core::ARTIFACTS_DIR)
        .join(USER_PROFILE_ARTIFACT);
    let access = crate::core::agent_sandbox::FileAccessCheck::for_workspace(workspace_path);
    match crate::core::data_access::read_note(&access, &path) {
        Ok(text) => text,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log_legacy!("[Memory] The user profile was not loaded: {e}");
            }
            String::new()
        }
    }
}

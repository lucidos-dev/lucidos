use async_trait::async_trait;
use lucidos_core::engine::boot_types::{
    BuildDeferral, BuildWatchRestart, ChangelogRelease, FrontendPreviewStatus, GuardExposure,
    NoticeView, VersionStatus,
};
use lucidos_core::engine::thread_events::{ContextCeiling, MessageOrigin};
use semver::Version;
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use uuid::Uuid;

use crate::engine::LucidosEngine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigUndoOutcome {
    Undone,
    NotFound,
    NotUndoable,
    MovedOn,
}

/// The authority an undo needs beyond a signed-in caller: what the same
/// change needs when it is made directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigUndoNeed {
    Caller,
    PermissionGrant,
    ServiceAccount,
    CredentialEnvName(String),
    Trigger(TriggerUndoNeed),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriggerUndoNeed {
    pub owner_grant: bool,
    pub ceiling: Option<ContextCeiling>,
    pub chat_pick: Option<TriggerChatPick>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerChatPick {
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub provider: Option<String>,
    pub continuing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigUndoCheck {
    NotFound,
    NotUndoable,
    Needs(ConfigUndoNeed),
}

#[derive(Debug)]
pub enum ConfigUndoError {
    Db(sqlx::Error),
    Apply(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveNoticeOutcome {
    UnknownId,
    Moved(bool),
}

pub fn running_release() -> Result<Version, String> {
    reported_release(
        crate::build_identity().release,
        crate::build_identity().release_dirty,
    )
}

/// INVARIANT: The release an engine on `release`, built `dirty`, reports for release notices.
///
/// A release-dirty stable build counts as the next patch. A pre-release keeps its
/// precedence even when dirty, so it never exposes a future stable notice.
/// `build.rs` keeps `dirty` false without git, so shipped installs never take this arm.
pub fn reported_release(release: &str, dirty: bool) -> Result<Version, String> {
    let mut version =
        Version::parse(release).map_err(|e| format!("{release} is not semver: {e}"))?;
    if dirty && version.pre.is_empty() {
        version.patch += 1;
    }
    Ok(version)
}

#[async_trait]
pub trait BootPort: Send + Sync + 'static {
    fn as_any(&self) -> &(dyn Any + Send + Sync);

    async fn changelog_releases(&self) -> Vec<ChangelogRelease>;

    async fn config_undo_need(
        &self,
        engine: &LucidosEngine,
        event_id: Uuid,
    ) -> Result<ConfigUndoCheck, sqlx::Error>;

    /// INVARIANT: `checked` is the need the caller was found to meet. An undo that
    /// needs anything else by now writes nothing and answers `MovedOn`.
    async fn undo_config_change(
        &self,
        engine: &LucidosEngine,
        event_id: Uuid,
        actor: MessageOrigin,
        checked: &ConfigUndoNeed,
    ) -> Result<ConfigUndoOutcome, ConfigUndoError>;

    async fn read_release_notices(
        &self,
        engine: &LucidosEngine,
        running: &Version,
        exposure: GuardExposure,
    ) -> NoticeView;

    async fn resolve_release_notice(
        &self,
        engine: &LucidosEngine,
        running: &Version,
        id: &str,
        shown_ids: Option<&[String]>,
        exposure: GuardExposure,
    ) -> Result<ResolveNoticeOutcome, sqlx::Error>;

    fn resolve_served_frontend_dir(&self, source: PathBuf, workspace_path: &Path) -> PathBuf;

    fn served_frontend_dir(&self) -> Option<PathBuf>;

    fn init_served_frontend(
        &self,
        engine: &LucidosEngine,
        handle: Arc<RwLock<PathBuf>>,
        source: PathBuf,
    );

    fn refresh_served_frontend_after_rebuild(&self, engine: &Arc<LucidosEngine>);

    async fn frontend_preview_status(&self) -> FrontendPreviewStatus;

    async fn start_frontend_preview(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Result<FrontendPreviewStatus, String>;

    async fn stop_frontend_preview(&self, engine: &LucidosEngine) -> FrontendPreviewStatus;

    async fn version_status(&self, engine: &LucidosEngine) -> VersionStatus;

    fn join_or_start_background_rebuild(&self, engine: &Arc<LucidosEngine>);

    async fn automatic_background_rebuild(&self, engine: &Arc<LucidosEngine>) -> BuildDeferral;

    fn restart_background_rebuild(&self, engine: &Arc<LucidosEngine>);

    async fn build_after_review(&self, engine: &Arc<LucidosEngine>);

    /// Trust the reviewed `commit` of `main`, and build what it brings.
    async fn trust_and_build(
        &self,
        engine: &Arc<LucidosEngine>,
        commit: &str,
        actor: MessageOrigin,
    ) -> Result<(), String>;

    async fn record_engine_version_activated(&self, engine: &LucidosEngine);

    fn published_engine_exe(&self) -> Option<PathBuf>;

    fn published_launch_dir(&self, exe: &Path) -> Option<PathBuf>;

    async fn request_build_watch_restart(
        &self,
        engine: &LucidosEngine,
        actor: MessageOrigin,
    ) -> Result<Option<BuildWatchRestart>, String>;

    async fn acknowledge_build_watch_notice(
        &self,
        engine: &LucidosEngine,
        notice_id: String,
        actor: MessageOrigin,
    ) -> Result<(), String>;

    fn build_watch_log_path(&self, engine: &LucidosEngine) -> Option<PathBuf>;

    /// The output that explains the last background build, whichever part of it failed.
    async fn engine_build_log_path(&self, engine: &LucidosEngine) -> PathBuf;
}

fn default_version_status() -> VersionStatus {
    VersionStatus {
        build_id: crate::build_identity().id.to_string(),
        update_available: false,
        disk_build_id: None,
        packaged: crate::runtime::is_packaged(),
        build_state: "idle",
        source_behind_head: false,
        shared_build_in_progress: false,
        head_commit: None,
        build_failure: None,
        build_elapsed_ms: None,
        build_queued: None,
        build_deferred: None,
        pending_commits: None,
        frontend_refresh_elapsed_ms: None,
        frontend_build_watch: None,
    }
}

impl LucidosEngine {
    pub fn register_boot_port(&self, port: Arc<dyn BootPort>) {
        let _ = self.boot_port.set(port);
    }

    pub fn boot_port(&self) -> Option<&Arc<dyn BootPort>> {
        self.boot_port.get()
    }

    pub async fn changelog_releases(&self) -> Vec<ChangelogRelease> {
        match self.boot_port() {
            Some(port) => port.changelog_releases().await,
            None => Vec::new(),
        }
    }

    pub async fn config_undo_need(
        &self,
        event_id: Uuid,
    ) -> Result<ConfigUndoCheck, ConfigUndoError> {
        match self.boot_port() {
            Some(port) => port
                .config_undo_need(self, event_id)
                .await
                .map_err(ConfigUndoError::Db),
            None => Err(ConfigUndoError::Apply("BootPort is not registered".into())),
        }
    }

    pub async fn undo_config_change(
        &self,
        event_id: Uuid,
        actor: MessageOrigin,
        checked: &ConfigUndoNeed,
    ) -> Result<ConfigUndoOutcome, ConfigUndoError> {
        match self.boot_port() {
            Some(port) => {
                port.undo_config_change(self, event_id, actor, checked)
                    .await
            }
            None => Err(ConfigUndoError::Apply("BootPort is not registered".into())),
        }
    }

    pub async fn read_release_notices(
        &self,
        running: &Version,
        exposure: GuardExposure,
    ) -> Result<NoticeView, String> {
        match self.boot_port() {
            Some(port) => Ok(port.read_release_notices(self, running, exposure).await),
            None => Err("BootPort is not registered".into()),
        }
    }

    pub async fn resolve_release_notice(
        &self,
        running: &Version,
        id: &str,
        shown_ids: Option<&[String]>,
        exposure: GuardExposure,
    ) -> Result<Result<ResolveNoticeOutcome, sqlx::Error>, String> {
        match self.boot_port() {
            Some(port) => Ok(port
                .resolve_release_notice(self, running, id, shown_ids, exposure)
                .await),
            None => Err("BootPort is not registered".into()),
        }
    }

    pub fn resolve_served_frontend_dir(&self, source: PathBuf, workspace_path: &Path) -> PathBuf {
        self.boot_port()
            .expect("BootPort must be registered before resolving served frontend dir")
            .resolve_served_frontend_dir(source, workspace_path)
    }

    pub fn served_frontend_dir(&self) -> Option<PathBuf> {
        self.boot_port()?.served_frontend_dir()
    }

    pub fn init_served_frontend(&self, handle: Arc<RwLock<PathBuf>>, source: PathBuf) {
        self.boot_port()
            .expect("BootPort must be registered before initializing served frontend")
            .init_served_frontend(self, handle, source);
    }

    pub fn refresh_served_frontend_after_rebuild(self: &Arc<Self>) {
        if let Some(port) = self.boot_port() {
            port.refresh_served_frontend_after_rebuild(self);
        }
    }

    pub async fn frontend_preview_status(&self) -> FrontendPreviewStatus {
        match self.boot_port() {
            Some(port) => port.frontend_preview_status().await,
            None => FrontendPreviewStatus::stopped(),
        }
    }

    pub async fn start_frontend_preview(
        &self,
        thread_id: Uuid,
    ) -> Result<FrontendPreviewStatus, String> {
        match self.boot_port() {
            Some(port) => port.start_frontend_preview(self, thread_id).await,
            None => Err("BootPort is not registered".into()),
        }
    }

    pub async fn stop_frontend_preview(&self) -> FrontendPreviewStatus {
        match self.boot_port() {
            Some(port) => port.stop_frontend_preview(self).await,
            None => FrontendPreviewStatus::stopped(),
        }
    }

    pub async fn version_status(&self) -> VersionStatus {
        match self.boot_port() {
            Some(port) => port.version_status(self).await,
            None => default_version_status(),
        }
    }

    pub fn join_or_start_background_rebuild(self: &Arc<Self>) {
        if let Some(port) = self.boot_port() {
            port.join_or_start_background_rebuild(self);
        }
    }

    pub async fn automatic_background_rebuild(self: &Arc<Self>) -> BuildDeferral {
        match self.boot_port() {
            Some(port) => port.automatic_background_rebuild(self).await,
            None => BuildDeferral::Admit,
        }
    }

    pub fn restart_background_rebuild(self: &Arc<Self>) {
        if let Some(port) = self.boot_port() {
            port.restart_background_rebuild(self);
        }
    }

    pub async fn trust_and_build(
        self: &Arc<Self>,
        commit: &str,
        actor: MessageOrigin,
    ) -> Result<(), String> {
        match self.boot_port() {
            Some(port) => port.trust_and_build(self, commit, actor).await,
            None => Err("BootPort is not registered".into()),
        }
    }

    pub async fn record_engine_version_activated(&self) {
        if let Some(port) = self.boot_port() {
            port.record_engine_version_activated(self).await;
        }
    }

    pub fn published_engine_exe(&self) -> Option<PathBuf> {
        self.boot_port()?.published_engine_exe()
    }

    pub fn published_launch_dir(&self, exe: &Path) -> Option<PathBuf> {
        self.boot_port()?.published_launch_dir(exe)
    }

    /// Restart the shared build-watch, or join the restart in progress.
    /// `Ok(None)` means this engine serves no build-watch checkout.
    pub async fn request_build_watch_restart(
        &self,
        actor: MessageOrigin,
    ) -> Result<Option<BuildWatchRestart>, String> {
        match self.boot_port() {
            Some(port) => port.request_build_watch_restart(self, actor).await,
            None => Ok(None),
        }
    }

    /// Hide a build-watch notice on every device. `Ok` means the ack is saved.
    pub async fn acknowledge_build_watch_notice(
        &self,
        notice_id: String,
        actor: MessageOrigin,
    ) -> Result<(), String> {
        match self.boot_port() {
            Some(port) => {
                port.acknowledge_build_watch_notice(self, notice_id, actor)
                    .await
            }
            None => Ok(()),
        }
    }

    pub fn build_watch_log_path(&self) -> Option<PathBuf> {
        self.boot_port()?.build_watch_log_path(self)
    }

    pub async fn engine_build_log_path(&self) -> Option<PathBuf> {
        Some(self.boot_port()?.engine_build_log_path(self).await)
    }
}

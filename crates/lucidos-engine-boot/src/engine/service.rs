use async_trait::async_trait;
use lucidos_core::engine::boot_types::{
    BuildDeferral, BuildWatchRestart, ChangelogRelease, FrontendBuildWatch, FrontendPreviewStatus,
    GuardExposure, NoticeView, VersionStatus,
};
use lucidos_core::engine::thread_events::MessageOrigin;
use lucidos_engine::engine::ports::boot::{
    BootPort, ConfigUndoCheck, ConfigUndoError, ConfigUndoNeed, ConfigUndoOutcome,
    ResolveNoticeOutcome,
};
use lucidos_engine::engine::LucidosEngine;
use semver::Version;
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use uuid::Uuid;

use super::background_build::BackgroundBuild;
use super::build_watch_tracking::BuildWatchExt;
use super::config_change;
use super::engine_version::{
    BuildState, DiskDirectionCache, EngineBuildRunner, EngineVersionExt, HeadShaCache,
    PendingCommitsCache, SelfHealState, SourceBehindCache, UnregisteredEngineBuildRunner,
    UpdateCheck, VersionTracking, PIN_ENGINE_VERSION_ENV,
};
use super::frontend_preview::{FrontendPreviewExt, RunningPreview};
use super::frontend_refresh::FrontendRefreshExt;
use super::release_notices;

pub struct BootService {
    pub(crate) build_state: std::sync::RwLock<BuildState>,
    pub(crate) version_tracking: VersionTracking,
    pub(crate) update_check: std::sync::Mutex<UpdateCheck>,
    pub(crate) source_behind_cache: SourceBehindCache,
    pub(crate) disk_direction_cache: std::sync::Mutex<DiskDirectionCache>,
    pub(crate) pending_commits_cache: PendingCommitsCache,
    pub(crate) head_sha_cache: HeadShaCache,
    pub(crate) self_heal_state: std::sync::Mutex<SelfHealState>,
    pub(crate) background_build: BackgroundBuild,
    pub(crate) engine_build_runner: Box<dyn EngineBuildRunner>,
    pub(crate) build_process_group: std::sync::atomic::AtomicU32,
    pub(crate) served_frontend: std::sync::OnceLock<Arc<std::sync::RwLock<PathBuf>>>,
    pub(crate) activated_frontend_commit: std::sync::Mutex<Option<String>>,
    pub(crate) served_commit_write_done:
        std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    pub(crate) served_frontend_source: std::sync::OnceLock<PathBuf>,
    pub(crate) frontend_refresh_generation: std::sync::atomic::AtomicU64,
    pub(crate) frontend_refresh_task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(crate) frontend_refresh_started: std::sync::Mutex<Option<(u64, std::time::Instant)>>,
    pub(crate) frontend_build_watch: std::sync::Mutex<Option<FrontendBuildWatch>>,
    pub(crate) frontend_worktree_pin_warned: std::sync::atomic::AtomicBool,
    pub(crate) frontend_preview: tokio::sync::Mutex<Option<RunningPreview>>,
    pub(crate) frontend_preview_lifecycle: tokio::sync::Mutex<()>,
}

impl BootService {
    pub fn new() -> Self {
        Self::with_runner(UnregisteredEngineBuildRunner)
    }

    pub fn with_runner(runner: impl EngineBuildRunner + 'static) -> Self {
        let version_tracking = VersionTracking::from_env();
        if version_tracking == VersionTracking::PinnedToBuild {
            crate::log_legacy!(
                "[Rebuild] engine version pinned to {} ({}): newer commits neither rebuild nor announce this engine",
                crate::build_identity().id,
                PIN_ENGINE_VERSION_ENV
            );
        }
        Self {
            build_state: std::sync::RwLock::new(BuildState::Idle),
            version_tracking,
            update_check: std::sync::Mutex::new(Default::default()),
            source_behind_cache: Default::default(),
            disk_direction_cache: std::sync::Mutex::new(Default::default()),
            pending_commits_cache: Default::default(),
            head_sha_cache: Default::default(),
            self_heal_state: std::sync::Mutex::new(Default::default()),
            background_build: Default::default(),
            engine_build_runner: Box::new(runner),
            build_process_group: std::sync::atomic::AtomicU32::new(0),
            served_frontend: std::sync::OnceLock::new(),
            activated_frontend_commit: std::sync::Mutex::new(None),
            served_commit_write_done: std::sync::Mutex::new(None),
            served_frontend_source: std::sync::OnceLock::new(),
            frontend_refresh_generation: std::sync::atomic::AtomicU64::new(0),
            frontend_refresh_task: std::sync::Mutex::new(None),
            frontend_refresh_started: std::sync::Mutex::new(None),
            frontend_build_watch: std::sync::Mutex::new(None),
            frontend_worktree_pin_warned: std::sync::atomic::AtomicBool::new(false),
            frontend_preview: tokio::sync::Mutex::new(None),
            frontend_preview_lifecycle: tokio::sync::Mutex::new(()),
        }
    }
}

impl Default for BootService {
    fn default() -> Self {
        Self::new()
    }
}

pub fn register(engine: &LucidosEngine) {
    engine.register_boot_port(Arc::new(BootService::new()));
}

pub fn register_with_checkout_runner(engine: &LucidosEngine) {
    engine.register_boot_port(Arc::new(BootService::with_runner(
        crate::engine_build::CheckoutEngineBuildRunner,
    )));
}

pub(crate) fn boot_service(engine: &LucidosEngine) -> &BootService {
    engine
        .boot_port()
        .expect(
            "BootService is not registered on LucidosEngine; call lucidos_engine_boot::register(&engine)",
        )
        .as_any()
        .downcast_ref::<BootService>()
        .expect("registered BootPort is not BootService")
}

#[async_trait]
impl BootPort for BootService {
    fn as_any(&self) -> &(dyn Any + Send + Sync) {
        self
    }

    async fn changelog_releases(&self) -> Vec<ChangelogRelease> {
        super::changelog::changelog_releases().await
    }

    async fn config_undo_need(
        &self,
        engine: &LucidosEngine,
        event_id: Uuid,
    ) -> Result<ConfigUndoCheck, sqlx::Error> {
        let Some(change) = config_change::stored_change(engine.pool(), event_id).await? else {
            return Ok(ConfigUndoCheck::NotFound);
        };
        Ok(match change.undo {
            Some(undo) => ConfigUndoCheck::Needs(undo.need_in(&engine.trigger_configs)),
            None => ConfigUndoCheck::NotUndoable,
        })
    }

    async fn undo_config_change(
        &self,
        engine: &LucidosEngine,
        event_id: Uuid,
        actor: MessageOrigin,
        checked: &ConfigUndoNeed,
    ) -> Result<ConfigUndoOutcome, ConfigUndoError> {
        let Some(change) = config_change::stored_change(engine.pool(), event_id)
            .await
            .map_err(ConfigUndoError::Db)?
        else {
            return Ok(ConfigUndoOutcome::NotFound);
        };
        let Some(undo) = change.undo else {
            return Ok(ConfigUndoOutcome::NotUndoable);
        };
        let targets = config_change::undo_targets(engine);
        let applied = config_change::apply_undo(&targets, event_id, undo, actor, checked)
            .await
            .map_err(|e| ConfigUndoError::Apply(e.to_string()))?;
        if applied {
            Ok(ConfigUndoOutcome::Undone)
        } else {
            Ok(ConfigUndoOutcome::MovedOn)
        }
    }

    async fn read_release_notices(
        &self,
        engine: &LucidosEngine,
        running: &Version,
        exposure: GuardExposure,
    ) -> NoticeView {
        let facts = release_notices::NoticeFacts::read(
            engine.pool(),
            engine.workspace_path(),
            &engine.trigger_configs,
            exposure,
        )
        .await;
        let cursor = release_notices::stored_cursor(engine.pool()).await;
        release_notices::view(release_notices::all(), running, &facts, cursor.as_deref())
    }

    async fn resolve_release_notice(
        &self,
        engine: &LucidosEngine,
        running: &Version,
        id: &str,
        shown_ids: Option<&[String]>,
        exposure: GuardExposure,
    ) -> Result<ResolveNoticeOutcome, sqlx::Error> {
        let notices = release_notices::all();
        if !notices.iter().any(|n| n.id == id) {
            return Ok(ResolveNoticeOutcome::UnknownId);
        }
        let facts = release_notices::NoticeFacts::read(
            engine.pool(),
            engine.workspace_path(),
            &engine.trigger_configs,
            exposure,
        )
        .await;
        let moved =
            release_notices::resolve(engine.pool(), notices, running, &facts, id, shown_ids)
                .await?;
        Ok(ResolveNoticeOutcome::Moved(moved))
    }

    fn resolve_served_frontend_dir(&self, source: PathBuf, workspace_path: &Path) -> PathBuf {
        super::store_frontend::serve_boot_frontend(source, workspace_path)
    }

    fn served_frontend_dir(&self) -> Option<PathBuf> {
        Some(self.served_frontend.get()?.read().unwrap().clone())
    }

    fn init_served_frontend(
        &self,
        engine: &LucidosEngine,
        handle: Arc<RwLock<PathBuf>>,
        source: PathBuf,
    ) {
        FrontendRefreshExt::init_served_frontend(engine, handle, source);
    }

    fn refresh_served_frontend_after_rebuild(&self, engine: &Arc<LucidosEngine>) {
        FrontendRefreshExt::refresh_served_frontend_after_rebuild(engine);
    }

    async fn frontend_preview_status(&self) -> FrontendPreviewStatus {
        match self.frontend_preview.lock().await.as_ref() {
            Some(p) => super::frontend_preview::preview_status_of(p),
            None => FrontendPreviewStatus::stopped(),
        }
    }

    async fn start_frontend_preview(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Result<FrontendPreviewStatus, String> {
        FrontendPreviewExt::start_frontend_preview(engine, thread_id).await
    }

    async fn stop_frontend_preview(&self, engine: &LucidosEngine) -> FrontendPreviewStatus {
        FrontendPreviewExt::stop_frontend_preview(engine).await
    }

    async fn version_status(&self, engine: &LucidosEngine) -> VersionStatus {
        EngineVersionExt::version_status(engine).await
    }

    fn join_or_start_background_rebuild(&self, engine: &Arc<LucidosEngine>) {
        EngineVersionExt::join_or_start_background_rebuild(engine);
    }

    async fn automatic_background_rebuild(&self, engine: &Arc<LucidosEngine>) -> BuildDeferral {
        EngineVersionExt::automatic_background_rebuild(engine).await
    }

    fn restart_background_rebuild(&self, engine: &Arc<LucidosEngine>) {
        EngineVersionExt::restart_background_rebuild(engine);
    }

    async fn build_after_review(&self, engine: &Arc<LucidosEngine>) {
        super::owner_message::build_after_review(engine).await;
    }

    async fn trust_and_build(
        &self,
        engine: &Arc<LucidosEngine>,
        commit: &str,
        actor: MessageOrigin,
    ) -> Result<(), String> {
        super::owner_message::trust_and_build(engine, commit, actor).await
    }

    async fn record_engine_version_activated(&self, engine: &LucidosEngine) {
        EngineVersionExt::record_engine_version_activated(engine).await;
    }

    fn published_engine_exe(&self) -> Option<PathBuf> {
        crate::paths::published_engine_exe()
    }

    fn published_launch_dir(&self, exe: &Path) -> Option<PathBuf> {
        crate::paths::published_launch_dir(exe)
    }

    async fn request_build_watch_restart(
        &self,
        engine: &LucidosEngine,
        actor: MessageOrigin,
    ) -> Result<Option<BuildWatchRestart>, String> {
        BuildWatchExt::request_build_watch_restart(engine, actor).await
    }

    async fn acknowledge_build_watch_notice(
        &self,
        engine: &LucidosEngine,
        notice_id: String,
        actor: MessageOrigin,
    ) -> Result<(), String> {
        BuildWatchExt::acknowledge_build_watch_notice(engine, notice_id, actor).await
    }

    fn build_watch_log_path(&self, engine: &LucidosEngine) -> Option<PathBuf> {
        BuildWatchExt::build_watch_log_path(engine)
    }

    async fn engine_build_log_path(&self, engine: &LucidosEngine) -> PathBuf {
        EngineVersionExt::engine_build_log_path(engine).await
    }
}

use super::super::*;

impl LucidosEngine {
    pub const DEFAULT_REPO_NAME: &'static str = lucidos_core::ports::git::DEFAULT_REPO_NAME;

    pub fn register_git_service(&self, service: Arc<dyn lucidos_core::ports::git::GitService>) {
        let _ = self.git_service.set(service);
    }

    pub fn git_service(&self) -> Option<&Arc<dyn lucidos_core::ports::git::GitService>> {
        self.git_service.get()
    }

    pub fn worktree_cleanup_active_threads(&self) -> Arc<dyn worktree_cleanup::ActiveThreads> {
        Arc::new(worktree_cleanup::EngineActiveThreads::new(
            self.agent_sessions.clone(),
            self.bash_background.clone(),
            self.terminals.clone(),
        ))
    }

    pub fn start_parent_callback_listener(self: &Arc<Self>) {
        let rx = PARENT_CALLBACK_RX.with(|cell| cell.borrow_mut().take());
        let Some(mut rx) = rx else {
            crate::log_legacy!("[FanOut] No parent callback receiver found — listener not started");
            return;
        };
        let engine = self.clone();
        tokio::spawn(async move {
            while let Some(cb) = rx.recv().await {
                let engine = engine.clone();
                tokio::spawn(async move {
                    crate::log_legacy!(
                        "[FanOut] Child {} completed, notifying parent {}",
                        cb.child_thread_id,
                        cb.parent_thread_id
                    );
                    if let Err(e) = engine
                        .notify_parent_of_child_completion(
                            cb.parent_thread_id,
                            cb.child_thread_id,
                            cb.child_completed_event_id,
                            cb.child_terminal_event_id,
                            cb.parent_is_coding_agent,
                        )
                        .await
                    {
                        crate::log_legacy!(
                            "[FanOut] Failed to notify parent {} of child {}: {}",
                            cb.parent_thread_id,
                            cb.child_thread_id,
                            e
                        );
                        // INVARIANT: The card already marked the parent awake, so a
                        // failure here would leave it reading "Requesting"
                        // with no turn behind it until the next boot. Report
                        // the failure instead: `ResponseFailed` settles the
                        // status and puts the error on the timeline.
                        //
                        // A terminal is right HERE and wrong in the fan-in's
                        // own rollback paths. This wake WAS delivered and
                        // consumed, so the next boot's
                        // `refire_unprocessed_child_completions` should skip
                        // this parent rather than re-drive a failed turn.
                        //
                        // Unlike this call's sibling turn-spawning sites, the
                        // wake can also fail BEFORE the turn starts, so the
                        // emit stays. It is anchored on the completion event,
                        // which is the turn's pre-emitted origin, so the gate
                        // drops it when the turn already settled itself.
                        crate::engine::failure_terminator::ensure_failure_terminator_emitted(
                            &engine.event_bus,
                            cb.parent_thread_id,
                            cb.child_completed_event_id,
                            None,
                            &e.to_string(),
                        )
                        .await;
                    }
                });
            }
        });
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn new(
        workspace_path: PathBuf,
        database_url: &str,
        provider_ctx: crate::llm::ProviderBuildContext,
        agent_host: Arc<dyn agent_host::AgentHost>,
        workspace_providers: Box<dyn provider_host::WorkspaceProviders>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let models = provider_ctx.model_registry.clone();
        Self::new_with_settlement(
            workspace_path,
            database_url,
            provider_ctx,
            agent_host,
            workspace_providers,
            Arc::new(crate::runtime::StubAgentBackend),
            crate::engine_test_support::test_coding_agent_drivers(Arc::new(move || models.clone())),
            None,
            &restore_boot::NormalRestoreSettlement,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn new_with_settlement(
        workspace_path: PathBuf,
        database_url: &str,
        provider_ctx: crate::llm::ProviderBuildContext,
        agent_host: Arc<dyn agent_host::AgentHost>,
        workspace_providers: Box<dyn provider_host::WorkspaceProviders>,
        agent_backend: Arc<dyn AgentBackend>,
        extracted_drivers: Vec<Arc<dyn crate::runtime::CodingAgentDriver>>,
        restore_boot: Option<crate::core::snapshot::first_boot::VerifiedRestoreBoot<'_>>,
        settlement: &dyn restore_boot::RestoreSettlement,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Self::new_with_settlement_timed(
            workspace_path,
            database_url,
            provider_ctx,
            agent_host,
            workspace_providers,
            agent_backend,
            extracted_drivers,
            restore_boot,
            settlement,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn new_with_settlement_timed(
        workspace_path: PathBuf,
        database_url: &str,
        provider_ctx: crate::llm::ProviderBuildContext,
        agent_host: Arc<dyn agent_host::AgentHost>,
        workspace_providers: Box<dyn provider_host::WorkspaceProviders>,
        agent_backend: Arc<dyn AgentBackend>,
        extracted_drivers: Vec<Arc<dyn crate::runtime::CodingAgentDriver>>,
        restore_boot: Option<crate::core::snapshot::first_boot::VerifiedRestoreBoot<'_>>,
        settlement: &dyn restore_boot::RestoreSettlement,
        boot_stages: Option<&mut crate::boot_report::BootStageTimer>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        match &restore_boot {
            Some(restore_boot) => restore_boot.validate_binding(&workspace_path, database_url)?,
            None => crate::core::snapshot::boot_guard::ensure_normal_boot(database_url)?,
        }
        Self::new_inner(
            workspace_path,
            database_url,
            provider_ctx,
            agent_host,
            workspace_providers,
            agent_backend,
            extracted_drivers,
            restore_boot,
            settlement,
            boot_stages,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn new_inner(
        workspace_path: PathBuf,
        database_url: &str,
        provider_ctx: crate::llm::ProviderBuildContext,
        agent_host: Arc<dyn agent_host::AgentHost>,
        workspace_providers: Box<dyn provider_host::WorkspaceProviders>,
        agent_backend: Arc<dyn AgentBackend>,
        extracted_drivers: Vec<Arc<dyn crate::runtime::CodingAgentDriver>>,
        restore_boot: Option<crate::core::snapshot::first_boot::VerifiedRestoreBoot<'_>>,
        settlement: &dyn restore_boot::RestoreSettlement,
        mut boot_stages: Option<&mut crate::boot_report::BootStageTimer>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        // INVARIANT: Install the subprocess-origin token before anything spawns a
        // subprocess. See `api::actor` module docs.
        crate::core::subprocess_origin::init_agent_origin_secret(Uuid::new_v4().to_string());

        // INVARIANT: Snapshot BEFORE `ArtifactManager::new` runs, because that call
        // git-inits the workspace itself if `.git/` is missing. We use this
        // flag below to decide whether to pin the allocated vite port — only
        // brand-new workspaces should get an auto-pinned `lucidos.toml`.
        let workspace_was_uninitialized = !workspace_path.join(".git").exists();

        let artifact_manager = ArtifactManager::new(workspace_path.clone())?;

        if let Err(e) = crate::core::ensure_workspace_gitignore_entries(&workspace_path) {
            log_legacy!(
                "[Startup] Failed to ensure workspace .gitignore entries: {}",
                e
            );
        }

        match crate::core::ensure_state_dir_excluded_from_file_backup(&workspace_path) {
            Ok(true) => log_legacy!("[Startup] Excluded .lucidos/ from file-level backup"),
            Ok(false) => {}
            Err(e) => log_legacy!(
                "[Startup] Failed to exclude .lucidos/ from file-level backup: {}",
                e
            ),
        }

        let behind_gateway = std::env::var("LUCIDOS_BIND_LOOPBACK")
            .is_ok_and(|v| crate::core::prefs::env_switch_is_on(&v));
        if workspace_was_uninitialized && !behind_gateway {
            match std::env::var("LUCIDOS_API_PORT")
                .ok()
                .and_then(|s| s.parse::<u16>().ok())
            {
                Some(vite_port) if vite_port >= crate::core::DEV_ENGINE_PORT_BASE => {
                    match crate::core::pin_workspace_vite_port(&workspace_path, vite_port) {
                        Ok(true) => log_legacy!(
                            "[Startup] Pinned vite port {} in lucidos.toml",
                            vite_port
                        ),
                        Ok(false) => {}
                        Err(e) => log_legacy!("[Startup] Failed to pin vite port in lucidos.toml: {}", e),
                    }
                }
                Some(vite_port) => log_legacy!(
                    "[Startup] LUCIDOS_API_PORT={} is below the {} minimum scripts/lib/ports.sh accepts, skipping lucidos.toml port pin",
                    vite_port,
                    crate::core::DEV_ENGINE_PORT_BASE
                ),
                None => log_legacy!(
                    "[Startup] LUCIDOS_API_PORT not set or invalid — skipping lucidos.toml port pin"
                ),
            }
        }

        crate::core::migrate_prompts_to_intents(&workspace_path);

        let pool = configure_engine_pool(sqlx::postgres::PgPoolOptions::new())
            .connect(database_url)
            .await?;

        if let Some(message) = crate::core::migration_marker::refuse_wiped_database(
            &workspace_path,
            database_url,
            &pool,
        )
        .await
        {
            crate::boot_failure::report(&message).await;
            return Err(message.into());
        }

        crate::boot_report::report(crate::boot_report::MIGRATING);
        let migrator = &crate::core::store::MIGRATOR;
        let migrate_started = std::time::Instant::now();
        let migrated = migrator.run(&pool).await;
        log_legacy!(
            "[Startup] Migrations checked in {}ms",
            migrate_started.elapsed().as_millis()
        );
        if let Err(e) = migrated {
            // INVARIANT: Some migration failures are TERMINAL — no respawn fixes them — and
            // the most common is an app DOWNGRADE onto a database a newer Lucidos
            // already migrated (`VersionMissing`). Translate those into something
            // the user can act on and hand it to the gateway BEFORE we exit, or
            // the splash spins forever on the neutral label while the real reason
            // sits in the engine log.
            //
            // `None` means retryable (a dropped connection, a transient IO fault):
            // report nothing, so the supervisor's respawn still gets its chance.
            // See `boot_failure`.
            if let Some(message) = crate::boot_failure::terminal_migration_message(
                &e,
                &crate::boot_failure::applied_versions(&pool).await,
                &crate::boot_failure::embedded_versions(migrator),
                env!("CARGO_PKG_VERSION"),
            ) {
                crate::boot_failure::report(&message).await;
                return Err(message.into());
            }
            return Err(e.into());
        }
        crate::core::git::install_git_sandbox(crate::core::agent_sandbox::GitSandbox::new(
            pool.clone(),
            workspace_path.clone(),
            database_url.to_string(),
            crate::core::database_is_gateway_managed(),
        ));
        crate::core::snapshot::restore_database::finish_access_after_migrations(&pool).await?;
        crate::core::migration_marker::record_migrated(&workspace_path, database_url, &pool).await;
        match crate::core::secret_store::boot::load_workspace_key(&pool, database_url).await {
            Ok(None) => {}
            Ok(Some(message)) => {
                crate::boot_failure::report(&message).await;
                return Err(message.into());
            }
            Err(e) => {
                if let Some(message) = e.downcast_ref::<sqlx::Error>().and_then(|db| {
                    crate::boot_failure::terminal_database_error_message(
                        db,
                        "the secret check at boot",
                        env!("CARGO_PKG_VERSION"),
                    )
                }) {
                    crate::boot_failure::report(&message).await;
                    return Err(message.into());
                }
                return Err(e);
            }
        }
        crate::core::secret_store::one_home::move_at_boot(&pool).await?;
        crate::core::backup::key::move_legacy_file_at_boot(&workspace_path);
        // INVARIANT: Subprocesses sign in as the agent role, which cannot read a secret
        // column. Without it, boot fails rather than hand out this role.
        let workspace_origin = crate::core::workspace_origin::of_this_engine();
        let agent_pref_specs: Vec<&'static crate::core::preference_catalog::PrefSpec> =
            extracted_drivers
                .iter()
                .flat_map(|driver| driver.pref_specs())
                .collect();
        crate::core::set_agent_database_url(
            crate::core::agent_role::provision_with_pref_specs(
                &pool,
                database_url,
                workspace_origin.as_deref(),
                &agent_pref_specs,
            )
            .await?,
        );
        // INVARIANT: The boot load in main.rs ran before this migrator. On a fresh database
        // it found no `models` table, and every model would read as unknown.
        crate::llm::model_registry::reload(&provider_ctx.model_registry, &pool).await;
        crate::engine::aux_purpose::seed_not_served(&pool, &provider_ctx.not_served).await;

        let event_store = EventStore::new(pool.clone());

        let (event_bus, parent_callback_rx) = event_bus::EventBus::new(pool.clone());
        // INVARIANT: Restored apply authority must be durably ended before any boot job
        // or subscriber can dispatch work. A failure keeps normal boot closed.
        settlement.settle(&event_bus, restore_boot).await?;
        let relocation = crate::core::workspace_relocation::at_boot(&event_bus, &workspace_path)
            .await
            .map_err(|e| format!("Rebasing paths after workspace relocation failed: {e}"))?;
        crate::core::secret_reference::install_notice_bus(&event_bus);
        crate::runtime::agent_sandbox::install_notice_bus(&event_bus);
        // INVARIANT: Recover durable archive jobs under both locks before live HTTP
        // routes or the scheduler can start another archive operation.
        let archive_job_slot = crate::core::snapshot::ArchiveJobSlot::default();
        crate::core::snapshot::service::Session::recover_at_boot(
            database_url,
            crate::core::base_path::workspace_id(),
            archive_job_slot.clone(),
            pool.clone(),
            Arc::new(event_bus.clone()),
        )
        .await?;
        let mut sublap = |name: &'static str| {
            if let Some(t) = boot_stages.as_deref_mut() {
                t.sublap(name);
            }
        };
        sublap("construction: pool & migrations");

        // INVARIANT: The DB backfills below and the read-only git repo
        // discovery (`main_worktree` + `root_commit_sha`) are independent, so
        // run them concurrently. All mutations that depend on `repo_root`
        // (starting with `auto_commit_safe_files_if_dirty`) stay sequential
        // below.
        let db_backfills = async {
            // INVARIANT: Run ImageDescribed backfill only after image payload
            // migration succeeds, so a transient error cannot set its
            // done-marker before `user_image_hashes` exist.
            match crate::core::image_migration::migrate_legacy_image_payloads_if_needed(
                &pool,
                &workspace_path,
            )
            .await
            {
                Ok((events, drafts)) => {
                    if events > 0 || drafts > 0 {
                        log_legacy!(
                            "[ImageMigration] migrated {} event(s) and {} draft(s) to content-addressed blobs",
                            events,
                            drafts
                        );
                    }
                    match crate::core::image_described_backfill::backfill_image_described_from_legacy_payload(
                        &pool,
                        &event_bus,
                    )
                    .await
                    {
                        Ok(0) => {}
                        Ok(n) => log_legacy!(
                            "[ImageDescribedBackfill] backfilled {} ImageDescribed event(s) from legacy MessageReceived rows",
                            n
                        ),
                        Err(e) => log_legacy!("[ImageDescribedBackfill] failed: {}", e),
                    }
                }
                Err(e) => log_legacy!("[ImageMigration] failed: {}", e),
            }

            let from_events = event_store.backfill_trigger_id_from_events().await?;
            if from_events > 0 {
                log_legacy!(
                    "[Engine] Backfilled {} thread_summaries rows: trigger_id NULL → first TriggerStarted event",
                    from_events
                );
            }

            let backfilled = event_store.backfill_trigger_id_v5_to_config_id().await?;
            if backfilled > 0 {
                log_legacy!(
                    "[Engine] Backfilled {} thread_summaries rows: trigger_id v5-hash → config.id",
                    backfilled
                );
            }

            let repo_names = event_store.backfill_repo_names_from_changes().await?;
            if repo_names > 0 {
                log_legacy!(
                    "[Engine] Backfilled {} repo_names rows from changes.repo_root (pre-RepositoryAdded repos)",
                    repo_names
                );
            }

            match crate::core::OAuthStore::split_joined_github_scopes(&pool).await {
                Ok(0) => {}
                Ok(n) => log_legacy!(
                    "[OAuth] Split the comma-joined scopes of {} GitHub account(s)",
                    n
                ),
                Err(e) => log_legacy!(
                    "[OAuth] Could not split comma-joined GitHub scopes, retrying at the next start: {}",
                    e
                ),
            }
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        };
        let git_discovery = async {
            let repo_root = git_ops::main_worktree().await;
            let default_repo_root_commit = if crate::paths::has_lucidos_source() {
                git_ops::root_commit_sha(&repo_root).await
            } else {
                None
            };
            (repo_root, default_repo_root_commit)
        };
        let (backfills_result, (repo_root, default_repo_root_commit)) =
            tokio::join!(db_backfills, git_discovery);
        backfills_result?;
        sublap("construction: backfills & repo discovery");

        let python_runtime = agent_backend.new_python(workspace_path.clone())?;

        let shipped_from = crate::paths::frontend_tree().unwrap_or_else(|_| repo_root.clone());
        let (system_widgets_dir, system_widgets_warning) = crate::core::resolve_system_widgets_dir(
            std::env::var(crate::core::system_widgets::SYSTEM_WIDGETS_DIR.env_var)
                .ok()
                .as_deref(),
            &shipped_from,
            crate::runtime::is_packaged(),
        );
        if let Some(warning) = &system_widgets_warning {
            log_legacy!("{}", warning);
        }
        let app_manager =
            Arc::new(AppManager::new(&workspace_path)?.with_system_widgets(system_widgets_dir));

        // INVARIANT: The embedding model that powers vector memory is a multi-hundred-MB
        // HuggingFace download on a cold cache (and a non-trivial ONNX load even
        // when warm), so it must NEVER block boot — a workspace should open
        // immediately regardless of the model. Construction fills the slot EMPTY;
        // `spawn_embedder_load` (from `main.rs`, once the engine is assembled)
        // loads the model in a background task and installs it live once it
        // lands. Until then every embed errors descriptively and consumers
        // degrade (memory tools report it, thread search → text-only, context
        // build skips recall — see `memory::EmbedderSlot`).
        let embedder = crate::memory::EmbedderSlot::empty();

        let browser_runtime = agent_backend.new_browser(workspace_path.clone(), pool.clone());

        let openai_api_key = crate::llm::provider_credentials::openai_api_key(&pool)
            .await
            .map(|(key, _source)| key);

        let user_profile =
            crate::engine::user_profile::UserProfileCache::load_from_workspace(&workspace_path);

        let user_timezone = crate::core::prefs::TIMEZONE
            .stored(&pool)
            .await
            .unwrap_or_default();

        if user_timezone.is_empty() {
            log_legacy!("[Engine] User timezone: not set (LLM will ask)");
        } else {
            log_legacy!("[Engine] User timezone: {}", user_timezone);
        }

        let user_language = crate::core::prefs::LANGUAGE
            .stored(&pool)
            .await
            .unwrap_or_default();

        if user_language.is_empty() {
            log_legacy!("[Engine] User language: not set (will detect from conversation)");
        } else {
            log_legacy!("[Engine] User language: {}", user_language);
        }

        let (system_knowhow_dir, system_knowhow_warning) = crate::core::resolve_system_knowhow_dir(
            std::env::var(crate::core::system_knowhow::SYSTEM_KNOWHOW_DIR.env_var)
                .ok()
                .as_deref(),
            &shipped_from,
            crate::runtime::is_packaged(),
        );
        if let Some(warning) = &system_knowhow_warning {
            log_legacy!("{}", warning);
        }

        if crate::paths::has_lucidos_source() {
            match crate::core::repositories::RepositoryStore::register(
                &pool,
                &event_bus,
                Self::DEFAULT_REPO_NAME,
                &repo_root.to_string_lossy(),
                None,
                default_repo_root_commit.as_deref(),
                None,
            )
            .await
            {
                // INVARIANT: The orphan repair must point at the actual registered id.
                Ok(repo) => match event_store
                    .backfill_cc_repo_id_to_deterministic(repo.id)
                    .await
                {
                    Ok(n) if n > 0 => log_legacy!(
                        "[Engine] Backfilled {} thread_summaries rows: cc_repo_id → {}",
                        n,
                        repo.id
                    ),
                    Ok(_) => {}
                    Err(e) => log_legacy!("[Startup] cc_repo_id backfill failed: {}", e),
                },
                Err(e) => log_legacy!(
                    "[Startup] Failed to register default Lucidos repository: {}",
                    e
                ),
            }
        } else {
            log_legacy!("[Startup] Packaged build (no source checkout) — skipping Lucidos source repo registration");
        }

        sublap("construction: config & repo registration");

        auto_commit_safe_files_if_dirty(&repo_root).await;
        sublap("construction: auto-commit dirty files");

        // INVARIANT: Must run before list_pending()-based reconciliation below, so any
        // recovered pending row is visible to the stale-branch discard.
        match event_bus
            .changes_projection()
            .rebuild_missing_with_relocation(relocation.as_ref())
            .await
        {
            Ok(0) => {}
            Ok(n) => log_legacy!("[Startup] Rebuilt {} missing change row(s) from events", n),
            Err(e) if relocation.is_some() => {
                return Err(
                    format!("Rebuilding changes after workspace relocation failed: {e}").into(),
                )
            }
            Err(e) => log_legacy!("[Startup] rebuild_missing_from_events failed: {}", e),
        }
        sublap("construction: rebuild changes projection");

        let stale_merges = match event_bus.changes_projection().with_merge_worktree().await {
            Ok(v) => v,
            Err(e) => {
                log_legacy!(
                    "[Startup] with_merge_worktree: {} — skipping stale merge cleanup",
                    e
                );
                Vec::new()
            }
        };
        // INVARIANT: A restore may keep temp merge trees. If its record cannot be read,
        // keep every tree this boot: an unreadable file must neither authorize
        // deletion nor stop the engine from starting.
        let database_options = pool.connect_options();
        let retained_worktrees = database_options
            .get_database()
            .ok_or_else(|| crate::core::snapshot::BoxError::from("no database name"))
            .and_then(crate::core::snapshot::store::Store::database_root)
            .and_then(|root| {
                crate::core::snapshot::worktree_exemptions::read(&root, &workspace_path)
            });
        let stale_merges = match &retained_worktrees {
            Ok(_) => stale_merges,
            Err(e) => {
                log_legacy!("[Startup] cannot read restore worktree exemptions ({e}); keeping stale merge state");
                Vec::new()
            }
        };
        let retained_worktrees = retained_worktrees.unwrap_or_default();
        for change in stale_merges {
            if let Some(merge) = change.merge_worktree() {
                let change_repo = std::path::PathBuf::from(&change.repo_root);
                let cleared = clear_unretained_temp_merge_state(
                    &change_repo,
                    std::path::Path::new(&merge.path),
                    &merge.temp_branch,
                    &change.branch_name,
                    &retained_worktrees,
                )
                .await;
                if let Some(tid) = change.thread_id {
                    event_bus
                        .emit_or_log(
                            event_bus::BusEvent::Thread {
                                thread_id: tid,
                                event: thread_events::ThreadEvent::MergeResolutionCleared {
                                    change_id: change.id.to_string(),
                                },
                                meta: thread_events::EventMeta::NONE,
                            },
                            "[Startup] MergeResolutionCleared",
                        )
                        .await;
                }
                match cleared {
                    TempMergeCleanup::Retained => {}
                    TempMergeCleanup::Cleared(Ok(())) => log_legacy!(
                        "[Startup] Cleaned up stale merge worktree for change {}",
                        change.id
                    ),
                    TempMergeCleanup::Cleared(Err(e)) => log_legacy!(
                        "[Startup] Stale merge state for change {} needs manual cleanup ({}): the merge columns are cleared, so nothing points at it any more",
                        change.id,
                        e
                    ),
                }
            }
        }

        crate::engine::in_place_merge::end_interrupted_applies(&pool, &event_bus).await;

        // INVARIANT: Surface — but do NOT discard — pending changes whose branches no
        // longer exist. The user resolves these from Review explicitly; the
        // engine never auto-discards on the user's behalf. Apply on a
        // missing-branch row will fail with a useful error and the user
        // can then click Discard. DB error degrades to "skip surfacing this
        // boot"; the projection is still authoritative for Review's UI.
        let stale = match event_bus.changes_projection().list_pending().await {
            Ok(v) => v,
            Err(e) => {
                log_legacy!(
                    "[Startup] list_pending: {} — skipping stale branch surface log",
                    e
                );
                Vec::new()
            }
        };
        for change in stale {
            let change_repo = std::path::PathBuf::from(&change.repo_root);
            let branch_ok = crate::engine::git_ops::git_answer(
                &["rev-parse", "--verify", &change.branch_name],
                &change_repo,
            )
            .await
            .or_unknown(true);
            if !branch_ok {
                log_legacy!(
                    "[Engine] Pending change {} references missing branch {} — left in Review for user to resolve",
                    change.id,
                    change.branch_name
                );
            }
        }
        sublap("construction: stale merge & apply cleanup");

        let user_dir = lucidos_home::path();

        if let Some(ref ud) = user_dir {
            lucidos_home::ensure_storage_root(ud)?;
            crate::core::user_dir::ensure_git_init(ud);
        }

        crate::core::grants::migration::run(user_dir.as_deref(), &workspace_path);

        // INVARIANT: One factory, so every gateway access shares one refresh lock. The
        // runtime credential subscriber rebuilds from the same context, so a
        // hot-swapped provider matches a fresh boot.
        let workspace_providers: Arc<dyn provider_host::WorkspaceProviders> =
            workspace_providers.into();
        let mut provider_build_ctx = provider_ctx;
        workspace_providers.bind_workspace(&pool, &event_bus, &mut provider_build_ctx);
        let crate::llm::ProviderBuildContext {
            vertex_project_id,
            vertex_location,
            vertex_token_cache,
            model_registry,
            ..
        } = provider_build_ctx.clone();
        let provider_build_ctx = Arc::new(provider_build_ctx);

        let crate::llm::ProviderBuildOutcome {
            llm,
            web_search,
            selection,
        } = workspace_providers
            .build_active(Some(&pool), &provider_build_ctx)
            .await?;
        log_legacy!("[Startup] LLM provider installed: {:?}", selection);

        // INVARIANT: Wrap the active provider in the swappable handle BEFORE the struct is
        // assembled, so the credential subscriber below shares the very handle
        // stored on `Self.llm` and its writes are seen by every read site.
        let llm_handle: Arc<std::sync::RwLock<Arc<dyn LlmProvider>>> =
            Arc::new(std::sync::RwLock::new(llm));
        let web_search_handle: Arc<std::sync::RwLock<Arc<crate::llm::WebSearchChain>>> =
            Arc::new(std::sync::RwLock::new(web_search));

        let engine_model_registry = model_registry.clone();

        spawn_vertex_region_subscriber(
            event_bus.subscribe(),
            vertex_location.clone(),
            pool.clone(),
        );
        spawn_models_registry_subscriber(event_bus.subscribe(), model_registry, pool.clone());
        crate::scheduler::notifications::spawn_answered_card_read_subscriber(
            event_bus.clone(),
            pool.clone(),
        );
        workspace_providers.start_gateway_watchers(&pool, &event_bus, &provider_build_ctx);
        workspace_providers
            .start_gateway_telemetry(&pool, &event_bus, &provider_build_ctx)
            .await;

        if !provider_build_ctx.model_is_mock {
            spawn_provider_config_subscriber(
                event_bus.subscribe(),
                llm_handle.clone(),
                web_search_handle.clone(),
                pool.clone(),
                provider_build_ctx.clone(),
                workspace_providers.clone(),
            );
        }

        migrate_legacy_auth_modules_dir(&workspace_path);

        // INVARIANT: Shared with SchedulerManager AND the Thread Queue (drain consults
        // trigger pause/deletion state), so all three see one registry.
        let trigger_configs: Arc<
            std::sync::RwLock<HashMap<String, crate::triggers::TriggerConfig>>,
        > = Arc::new(std::sync::RwLock::new(HashMap::new()));
        // INVARIANT: Shared with the Thread Queue too: its overflow guard performs a real
        // trigger write, and a lock only the engine held would not serialize it.
        let trigger_write_lock = Arc::new(tokio::sync::Mutex::new(()));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let event_wait_service: Arc<
            std::sync::OnceLock<Arc<dyn crate::engine::ports::event_wait::EventWaitPort>>,
        > = Arc::new(std::sync::OnceLock::new());

        let coding_agent_ctx = crate::runtime::CodingAgentContext {
            event_bus: event_bus.clone(),
            model_registry: engine_model_registry.clone(),
            llm: llm_handle.clone(),
        };
        for driver in &extracted_drivers {
            driver.attach_workspace(&coding_agent_ctx);
        }
        let default_id = if extracted_drivers
            .iter()
            .any(|driver| driver.id().as_str() == CodingAgent::LEGACY_DEFAULT.as_str())
        {
            CodingAgent::LEGACY_DEFAULT.agent_id()
        } else {
            extracted_drivers
                .first()
                .ok_or("LucidosEngine requires at least one registered CodingAgentDriver")?
                .id()
                .clone()
        };
        let agent_registry = crate::runtime::AgentRegistry::new(extracted_drivers, default_id)?;
        event_bus.set_coding_selection_validator(Arc::new(agent_registry.clone()));
        let agent_runtimes: HashMap<CodingAgent, Arc<dyn AgentRuntime>> = agent_registry
            .registered_coding_agents()
            .into_iter()
            .filter_map(|agent| {
                agent_registry.get_agent(agent).map(|driver| {
                    (
                        agent,
                        crate::runtime::agent_driver::DriverRuntimeAdapter::wrap(
                            agent,
                            Arc::clone(driver),
                        ),
                    )
                })
            })
            .collect();
        let engine = Self {
            projection_checkpoints: Default::default(),
            agent_host,
            agent_backend,
            artifact_manager,
            event_store,
            python_runtime,
            browser_runtime,
            app_manager,
            // INVARIANT: The swappable provider handle, shared with the credential
            // subscriber spawned above (built before this struct so both sides
            // hold the same lock).
            llm: llm_handle,
            web_search: web_search_handle,
            embedder,
            memory_index: std::sync::OnceLock::new(),
            memory_service: std::sync::OnceLock::new(),
            context_service: std::sync::OnceLock::new(),
            summary_tree_service: std::sync::OnceLock::new(),
            vertex_project_id,
            vertex_location,
            vertex_token_cache,
            model_registry: engine_model_registry,
            provider_context: provider_build_ctx,
            workspace_providers,
            openai_api_key,
            summarizing_threads: Default::default(),
            rebuilding_memory: Arc::new(AtomicBool::new(false)),
            cancel_rebuild: Arc::new(AtomicBool::new(false)),
            shutting_down,
            archive_job_slot,
            database_health: Default::default(),
            api_router: std::sync::OnceLock::new(),
            restart_actor: std::sync::Mutex::new(None),
            teardown_actor: std::sync::Mutex::new(None),
            teardown_handover: Default::default(),
            pending_switch_resumes: std::sync::Mutex::new(Vec::new()),
            active_threads: Arc::new(std::sync::Mutex::new(HashMap::new())),
            thread_completion: Arc::new(std::sync::Mutex::new(HashMap::new())),
            cc_commands_cache: tokio::sync::RwLock::new(Self::load_cc_commands_cache(
                &workspace_path,
                agent_registry.legacy_default_id(),
            )),
            proxy_wasm_state: std::sync::OnceLock::new(),
            workspace_path,
            repo_root: repo_root.clone(),
            user_dir,
            system_knowhow_dir,
            user_profile,
            user_timezone: tokio::sync::RwLock::new(user_timezone),
            user_language: tokio::sync::RwLock::new(user_language),
            input_order: event_bus.input_order.clone(),
            event_bus: {
                // INVARIANT: parent_callback_rx is stored temporarily in a thread-local;
                // it's extracted and wired up after Arc::new(engine) via start_parent_callback_listener().
                PARENT_CALLBACK_RX.with(|cell| cell.borrow_mut().replace(parent_callback_rx));
                event_bus
            },
            presence_tracker: crate::engine::presence_tracker::PresenceTracker::new(),
            sse_connections: crate::engine::sse_connections::SseConnectionCounter::new(),
            voice_sessions: crate::engine::ports::voice::LiveVoiceSessions::new(),
            voice_call_host: std::sync::OnceLock::new(),
            git_service: std::sync::OnceLock::new(),
            threads_being_named: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            pool,
            proxy_token_cache: Arc::new(
                lucidos_core::engine::proxy_token_cache::ProxyTokenCache::new(),
            ),
            pending_captures: Arc::default(),
            pending_widget_fits: Arc::default(),
            widget_fit_sessions: Arc::default(),
            event_hook_catalog: std::sync::OnceLock::new(),
            pending_installs: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            pending_uninstalls: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            frontend_origin: std::sync::Mutex::new(None),
            agent_sessions: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            #[cfg(any(test, feature = "test-support"))]
            claim_wait_observer: Default::default(),
            sign_in_contexts: Default::default(),
            sent_device_contexts: Arc::default(),
            apply_claims: Arc::default(),
            apply_now_claims: Arc::default(),
            find_cache: Default::default(),
            session_spawn_gate: Default::default(),
            agent_runtimes,
            agent_registry,
            live_waits: crate::engine::ports::event_wait::LiveWaitsHandle::new(
                event_wait_service.clone(),
            ),
            remembered_requests: crate::engine::ports::event_wait::RememberedRequestsHandle::new(
                event_wait_service.clone(),
            ),
            cc_system_prompts: std::sync::Mutex::new(HashMap::new()),
            pending_app_spawn: std::sync::Mutex::new(HashMap::new()),
            accepted_messages: Default::default(),
            turn_start_gate: Default::default(),
            cc_startup_semaphore: Arc::new(tokio::sync::Semaphore::new(2)),
            guard_service: std::sync::OnceLock::new(),
            pending_agent_permission: Arc::new(std::sync::Mutex::new(
                agent_permission::PermissionState::default(),
            )),
            pending_command_permission: Arc::new(std::sync::Mutex::new(
                agent_permission::PermissionState::default(),
            )),
            pending_mcp_permission: Arc::new(std::sync::Mutex::new(
                agent_permission::PermissionState::default(),
            )),
            question_wait_registry: crate::engine::ports::event_wait::QuestionWaitHandle::new(
                event_wait_service.clone(),
            ),
            pending_apply_actors: pending_apply_actors::PendingApplyActors::default(),
            machine_made_workspace: is_machine_made_engine(
                cfg!(feature = "e2e-test-hooks"),
                workspace_origin.as_deref(),
                e2e_isolate_origin_env(),
            ),
            origin_isolated: is_origin_isolated(
                cfg!(feature = "e2e-test-hooks"),
                workspace_origin.as_deref(),
                e2e_isolate_origin_env(),
            ),
            follow_main_nudge: tokio::sync::Notify::new(),
            landing_service: std::sync::OnceLock::new(),
            self_arc: std::sync::OnceLock::new(),
            trigger_configs,
            trigger_groups: Arc::default(),
            trigger_group_write_lock: Arc::new(tokio::sync::Mutex::new(())),
            trigger_write_lock,
            scheduler_service: std::sync::OnceLock::new(),
            boot_port: std::sync::OnceLock::new(),
            proxy_port: std::sync::OnceLock::new(),
            tool_registry_port: std::sync::OnceLock::new(),
            chat_port: std::sync::OnceLock::new(),
            agent_loop_port: std::sync::OnceLock::new(),
            agent_session_port: std::sync::OnceLock::new(),
            bash_background: crate::engine::ports::event_wait::BackgroundBashHandle::new(
                event_wait_service.clone(),
            ),
            terminals: crate::engine::terminal::TerminalRegistry::new(),
            thread_queue: crate::engine::ports::event_wait::ThreadQueueHandle::new(
                event_wait_service.clone(),
            ),
            event_wait_service,
        };
        sublap("construction: providers & assembly");
        crate::engine::aux_purpose::notify_judge_retirements(
            &engine.pool,
            &engine.model_registry,
            &crate::engine::aux_purpose::Reach::configured_on(engine.current_provider().as_ref()),
            &engine.event_bus,
        )
        .await?;
        Ok(engine)
    }

    fn load_cc_commands_cache(
        workspace: &std::path::Path,
        legacy_default: &lucidos_core::runtime::AgentId,
    ) -> HashMap<String, CcCommandsInfo> {
        let path = workspace.join(".lucidos/cc-commands.json");
        match std::fs::read_to_string(&path) {
            Ok(json) => {
                let raw: HashMap<String, CcCommandsInfo> = serde_json::from_str(&json)
                    .unwrap_or_else(|e| {
                        log_legacy!("[CodingAgent] Failed to parse CC commands cache: {}", e);
                        HashMap::new()
                    });
                raw.into_iter()
                    .map(|(k, v)| {
                        (
                            crate::runtime::agent_commands::normalize_commands_cache_key(
                                &k,
                                legacy_default,
                            ),
                            v,
                        )
                    })
                    .collect()
            }
            Err(_) => HashMap::new(),
        }
    }
}
pub(crate) fn configure_engine_pool(
    opts: sqlx::postgres::PgPoolOptions,
) -> sqlx::postgres::PgPoolOptions {
    crate::core::pool_release::discard_leaked_transactions(opts)
        .max_connections(50)
        .acquire_timeout(std::time::Duration::from_secs(60))
        // INVARIANT: Every workspace's engine shares one Postgres, and each backend
        // costs it ~20 MB, so a burst must not keep its backends open.
        // sqlx hands out the oldest idle connection first, so steady light
        // traffic keeps every one warm and idle_timeout alone never fires.
        // The short max_lifetime retires them, and the pool reopens only
        // what concurrent demand needs.
        .idle_timeout(std::time::Duration::from_secs(60))
        .max_lifetime(std::time::Duration::from_secs(300))
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("SET hnsw.ef_search = 100")
                    .execute(&mut *conn)
                    .await?;
                // INVARIANT: Lucidos is an OLTP workload; disable Postgres LLVM JIT
                // so misestimated recursive CTE plans do not spend 200-500ms per
                // request compiling expressions.
                sqlx::query("SET jit = off").execute(&mut *conn).await?;
                Ok(())
            })
        })
}

#[doc(hidden)]
pub enum TempMergeCleanup {
    Retained,
    Cleared(Result<(), String>),
}

#[doc(hidden)]
pub async fn clear_unretained_temp_merge_state(
    repo: &std::path::Path,
    worktree: &std::path::Path,
    temp_branch: &str,
    change_branch: &str,
    retained: &std::collections::BTreeSet<std::path::PathBuf>,
) -> TempMergeCleanup {
    if retained.iter().any(|path| worktree.starts_with(path)) {
        log_legacy!("[Startup] Preserving temp merge worktree retained by snapshot restore");
        return TempMergeCleanup::Retained;
    }
    TempMergeCleanup::Cleared(
        crate::engine::git_ops::clear_temp_merge_state(
            repo,
            worktree,
            temp_branch,
            change_branch,
            "[Startup]",
        )
        .await,
    )
}

pub const E2E_ISOLATE_ORIGIN_ENV: &str = "LUCIDOS_E2E_ISOLATE_ORIGIN";

fn e2e_isolate_origin_env() -> bool {
    std::env::var_os(E2E_ISOLATE_ORIGIN_ENV)
        .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
}

/// INVARIANT: Any e2e-test-hooks build, gateway e2e workspace, or harness-flagged
/// e2e engine is isolated from origin.
pub fn is_origin_isolated(
    e2e_test_hooks: bool,
    workspace_origin: Option<&str>,
    env_isolate: bool,
) -> bool {
    e2e_test_hooks || workspace_origin == Some("e2e") || env_isolate
}

/// INVARIANT: Origin-isolated e2e engines and machine-made origins never land or
/// emit factory main-check facts.
pub fn is_machine_made_engine(
    e2e_test_hooks: bool,
    workspace_origin: Option<&str>,
    env_isolate: bool,
) -> bool {
    is_origin_isolated(e2e_test_hooks, workspace_origin, env_isolate)
        || crate::core::workspace_origin::is_machine_made(workspace_origin)
}

#[cfg(test)]
mod tests {
    use super::{configure_engine_pool, is_machine_made_engine, is_origin_isolated};
    use crate::test_support::{setup_test_db, teardown_test_db};
    use lucidos_core::test_support::test_db_url;

    #[test]
    fn is_origin_isolated_covers_e2e_hooks_origin_and_env_only() {
        assert!(is_origin_isolated(true, None, false));
        assert!(is_origin_isolated(true, Some("user"), false));
        assert!(is_origin_isolated(false, Some("e2e"), false));
        assert!(is_origin_isolated(false, Some("unknown"), true));
        assert!(is_origin_isolated(false, None, true));

        assert!(!is_origin_isolated(false, None, false));
        assert!(!is_origin_isolated(false, Some("user"), false));
        assert!(!is_origin_isolated(false, Some("unknown"), false));
        assert!(!is_origin_isolated(false, Some("agent"), false));
        assert!(!is_origin_isolated(false, Some("demo"), false));
        assert!(!is_origin_isolated(false, Some("eval"), false));
    }

    #[test]
    fn is_machine_made_engine_covers_e2e_and_machine_made_origins() {
        assert!(is_machine_made_engine(true, None, false));
        assert!(is_machine_made_engine(false, None, true));
        for origin in ["agent", "demo", "eval", "e2e"] {
            assert!(
                is_machine_made_engine(false, Some(origin), false),
                "{origin}"
            );
        }
        assert!(!is_machine_made_engine(false, None, false));
        assert!(!is_machine_made_engine(false, Some("user"), false));
        assert!(!is_machine_made_engine(false, Some("unknown"), false));
    }

    #[tokio::test]
    async fn engine_pool_sets_hnsw_ef_search_and_disables_jit() {
        let (_seed_pool, db) = setup_test_db().await;
        let url = test_db_url(&db);

        let pool = configure_engine_pool(sqlx::postgres::PgPoolOptions::new())
            .connect(&url)
            .await
            .expect("connect with production engine pool config");

        let (jit,): (String,) = sqlx::query_as("SHOW jit")
            .fetch_one(&pool)
            .await
            .expect("SHOW jit");
        let (ef_search,): (String,) = sqlx::query_as("SHOW hnsw.ef_search")
            .fetch_one(&pool)
            .await
            .expect("SHOW hnsw.ef_search");

        assert_eq!(jit, "off", "engine pool must disable Postgres JIT");
        assert_eq!(
            ef_search, "100",
            "engine pool must preserve hnsw.ef_search = 100"
        );

        pool.close().await;
        teardown_test_db(&db).await;
    }
}

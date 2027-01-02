use crate::engine::agent_session::prompts::{
    app_worktree_recovery_system_prompt, app_worktree_system_prompt,
    conflict_resolution_system_prompt, external_repo_recovery_system_prompt,
    external_repo_system_prompt, lane_thread_system_prompt, recovery_system_prompt, spawn_prompts,
    sub_thread_section, worktree_system_prompt, SessionContext, SpawnPromptInputs,
};
use crate::engine::agent_session::spawn::{
    recover_renamed_branch, resolve_branch_for_resume, BranchResolution, FreshBranch,
};
use crate::engine::git_ops::{
    add_paths_to_repo_exclude, install_coding_agent_diff_hook, resolve_worktree_base, worktree_add,
    BranchScope,
};
use crate::engine::worktree_artifacts::WORKTREE_EXCLUDE_PATHS;
use crate::engine::worktree_files::{read_in_worktree, write_marker};
use crate::engine::worktree_provision::{
    provision_generated_files, provision_node_modules, setup_sandbox,
};
use crate::engine::LucidosEngine;
use std::path::PathBuf;
use uuid::Uuid;

pub(super) struct SpawnWorktreeContext {
    pub(super) cwd: PathBuf,
    pub(super) system_prompt: String,
    pub(super) session_context: SessionContext,
    pub(super) branch_name: String,
    pub(super) worktree_path: Option<PathBuf>,
    pub(super) interactive_session: bool,
    pub(super) branch_note: Option<String>,
    pub(super) resume_session_id: Option<String>,
    pub(super) branch_gone: bool,
    pub(super) worktree_created: bool,
    pub(super) branch_created: bool,
    pub(super) fork_sha: Option<String>,
    pub(super) review_range: Option<crate::engine::thread_events::ReviewRange>,
}

#[easy_ext::ext(SpawnContextExt)]
pub(crate) impl LucidosEngine {
    #[allow(clippy::too_many_arguments)]
    async fn resolve_run_worktree_context(
        &self,
        recovery_worktree: Option<(PathBuf, String)>,
        conflict_change: &Option<crate::core::changes::Change>,
        lane_duty: Option<&crate::engine::landing_lane::LaneDuty>,
        system_prompt_override: Option<String>,
        app_spawn_id: &Option<String>,
        is_app_spawn: bool,
        is_external_repo: bool,
        external_repo_name: Option<String>,
        repo_name: Option<String>,
        workspace_name: &str,
        repo_root: &std::path::Path,
        repo_id: &Option<String>,
        idle_anchor: &crate::engine::agent_session::resume::IdleAnchor,
        resume_worktree_path: Option<PathBuf>,
        resume_branch: Option<String>,
        mut resume_session_id: Option<String>,
        thread_id: Uuid,
        cc_start: std::time::Instant,
        coding_agent: crate::runtime::CodingAgent,
    ) -> Result<SpawnWorktreeContext, Box<dyn std::error::Error + Send + Sync>> {
        if let Some(reason) = crate::runtime::agent_sandbox::repository_refusal(
            &self.pool,
            self.workspace_path(),
            repo_root,
        )
        .await
        {
            return Err(crate::engine::start_failure::AgentStartFailure::startup(
                reason,
            ));
        }
        let mut branch_note: Option<String> = None;
        let mut branch_gone = false;
        let mut base_ref: Option<String> = None;
        let mut fork_sha: Option<String> = None;
        let review_range =
            crate::core::store::review::thread_review_range(&self.pool, thread_id).await?;
        let (
            cwd,
            system_prompt,
            branch_name,
            worktree_path,
            interactive_session,
            worktree_created,
            branch_created,
        ) = if let Some((wt_path, branch)) = recovery_worktree {
            log_legacy!(
                "[AgentSession] Starting recovery session on orphaned worktree: {} (branch {})",
                wt_path.display(),
                branch
            );
            let system_prompt = if let Some(sp) = system_prompt_override {
                sp
            } else if let Some(ref app_id) = app_spawn_id {
                app_worktree_recovery_system_prompt(workspace_name, app_id)
            } else if let Some(ref name) = external_repo_name {
                external_repo_recovery_system_prompt(name)
            } else {
                recovery_system_prompt(workspace_name)
            };
            (
                wt_path.clone(),
                system_prompt,
                branch,
                Some(wt_path),
                true,
                false,
                false,
            )
        } else if let Some(duty) = lane_duty {
            self.ensure_lane_worktree(duty, repo_root)
                .await
                .map_err(|e| {
                    crate::engine::start_failure::AgentStartFailure::startup(format!(
                        "The lane worktree could not be prepared: {e}"
                    ))
                })?;
            let cwd = duty.worktree.path.clone();
            (
                cwd.clone(),
                lane_thread_system_prompt().to_string(),
                duty.worktree.branch.clone(),
                Some(cwd),
                false,
                false,
                false,
            )
        } else if let Some(ref change) = conflict_change {
            let merge = change
                .merge_worktree()
                .ok_or("Conflict change has no merge worktree. Was the merge started?")?;
            let cwd = PathBuf::from(&merge.path);
            let system_prompt = conflict_resolution_system_prompt().to_string();
            // INVARIANT: The merge worktree + temp branch belong to the in-progress
            // merge, not to this spawn — keep them on failure.
            (
                cwd.clone(),
                system_prompt,
                merge.temp_branch.clone(),
                Some(cwd),
                false,
                false,
                false,
            )
        } else if let Some(ref range) = review_range {
            let snapshot_path = crate::engine::review_snapshot::create_review_snapshot(
                repo_root,
                self.workspace_path(),
                thread_id,
                &range.head_sha,
            )
            .await?;
            log_legacy!(
                "[AgentSession] Created detached review snapshot at {} ({}..{})",
                snapshot_path.display(),
                &range.base_sha[..range.base_sha.len().min(12)],
                &range.head_sha[..range.head_sha.len().min(12)],
            );
            let system_prompt = system_prompt_override.unwrap_or_else(|| {
                format!(
                    "You are running inside a read-only Lucidos review sub-thread.\n\
                     Your working directory is a detached git snapshot at {head} (base {base}).\n\
                     You MUST NOT edit files, run mutating commands, or ask the user questions.\n\
                     Read the diff (`git -c core.quotePath=false diff --no-ext-diff --no-textconv --no-renames {base}...{head} --`) \
                     and the relevant source files, then return ONLY the required JSON verdict object \
                     listing every changed file in `changed_files`.",
                    base = range.base_sha,
                    head = range.head_sha,
                )
            });
            (
                snapshot_path.clone(),
                system_prompt,
                String::new(),
                Some(snapshot_path),
                false,
                false,
                false,
            )
        } else {
            let thread_name = self
                .event_store
                .thread_display_title(thread_id)
                .await
                .unwrap_or_default();
            let scope = match app_spawn_id {
                Some(ref app_id) => BranchScope::App(app_id.clone()),
                None => BranchScope::Repo(
                    repo_name.unwrap_or_else(|| BranchScope::LUCIDOS_REPO.to_string()),
                ),
            };
            // INVARIANT: Kept alive past the resolution: the create below re-derives
            // through it when a concurrent spawn takes the allocated name.
            let fresh = FreshBranch {
                repo_root,
                agent: coding_agent,
                scope,
                thread_name: &thread_name,
                thread_id,
            };
            let BranchResolution {
                branch_name,
                reusing_branch,
                resume_session_id: validated_sid,
                gone,
            } = resolve_branch_for_resume(&fresh, resume_session_id, resume_branch.as_deref())
                .await;
            resume_session_id = validated_sid;
            branch_gone = gone.is_some();

            let caller_worktree = match resume_worktree_path.as_ref() {
                Some(p) if crate::engine::git_ops::is_live_worktree_at(p).await => Some(p.clone()),
                _ => None,
            };
            if let Some(ref caller) = caller_worktree {
                log_legacy!(
                    "[AgentSession] Using caller-supplied worktree path for resume: {}",
                    caller.display()
                );
            } else if let Some(ref skipped) = resume_worktree_path {
                log_legacy!(
                    "[AgentSession] Caller-supplied worktree path {} is missing or not a live linked worktree — falling back to branch lookup",
                    skipped.display()
                );
            }

            let resolved_path = if let Some(ref p) = caller_worktree {
                p.clone()
            } else {
                crate::engine::session_queries::resolve_worktree_path(
                    self.pool(),
                    thread_id,
                    self.workspace_path(),
                    repo_root,
                    if reusing_branch {
                        Some(&branch_name)
                    } else {
                        None
                    },
                )
                .await
            };

            let existing_worktree = if crate::engine::git_ops::is_live_worktree_at(&resolved_path)
                .await
            {
                Some(resolved_path.clone())
            } else {
                if resolved_path.exists() {
                    log_legacy!(
                            "[AgentSession] worktree path {} exists but is not a live linked worktree (stranded) — recreating instead of running against the enclosing repo",
                            resolved_path.display()
                        );
                }
                None
            };

            let wt_path = if let Some(ref existing) = existing_worktree {
                log_legacy!(
                    "[AgentSession] Reusing existing worktree at {} for branch {}",
                    existing.display(),
                    branch_name
                );
                existing.clone()
            } else {
                resolved_path
            };

            let mut branch_name = if let Some(ref existing) = existing_worktree {
                if reusing_branch {
                    match crate::engine::agent_session::external_edits::verify_branch(
                        existing,
                        &branch_name,
                    )
                    .await
                    {
                        Ok(()) => branch_name,
                        Err(mismatch) => {
                            // INVARIANT: A branch that provably continues the tracked one
                            // (e.g. the agent's own `git checkout -b feature-1234`)
                            // keeps the session. An external repo adopts it, as a
                            // skill's ticket branch. An internal thread resumes on
                            // it but keeps tracking the engine-named branch, so
                            // Apply has a stable one. Anything else is refused.
                            //
                            // The proof needs git to have NAMED a different
                            // branch. `Unanswered` means the probe timed out or
                            // could not run, so nothing is known. Sending it
                            // here only re-runs the same `rev-parse` to guess.
                            // The helper refuses a re-read that reports the
                            // branch we already expected, so the cost is a
                            // wasted probe rather than a false adoption.
                            let probe_named_a_branch = matches!(
                                mismatch,
                                crate::engine::agent_session::external_edits::BranchMismatch::OnOtherBranch { .. }
                                    | crate::engine::agent_session::external_edits::BranchMismatch::Detached { .. }
                            );
                            let continuing = if probe_named_a_branch {
                                crate::engine::agent_session::external_edits::branch_continuing_tracked(
                                    repo_root,
                                    existing,
                                    &branch_name,
                                    idle_anchor,
                                )
                                .await
                            } else {
                                None
                            };
                            match continuing {
                                Some(new_branch) if is_external_repo => {
                                    log_legacy!(
                                        "[AgentSession] Adopting renegade branch '{}' (was expecting '{}') for thread {}",
                                        new_branch,
                                        branch_name,
                                        thread_id
                                    );
                                    branch_note = Some(
                                        crate::engine::agent_session::external_edits::build_adoption_note(&new_branch),
                                    );
                                    new_branch
                                }
                                Some(side_branch) => {
                                    log_legacy!(
                                        "[AgentSession] Resuming thread {} on its side branch '{}', still tracking '{}'",
                                        thread_id,
                                        side_branch,
                                        branch_name
                                    );
                                    branch_note = Some(
                                        crate::engine::agent_session::external_edits::side_branch_note(
                                            &side_branch,
                                            &branch_name,
                                        ),
                                    );
                                    branch_name
                                }
                                None => {
                                    log_legacy!(
                                        "[AgentSession] Refusing spawn for thread {}: {}",
                                        thread_id,
                                        mismatch
                                    );
                                    return Err(format!(
                                        "Refusing to spawn the coding agent: {}",
                                        mismatch
                                    )
                                    .into());
                                }
                            }
                        }
                    }
                } else {
                    let recovered = match gone {
                        Some(gone) if is_external_repo => {
                            recover_renamed_branch(repo_root, existing, gone, idle_anchor).await
                        }
                        _ => None,
                    };
                    if let Some(recovered) = recovered {
                        branch_gone = false;
                        branch_note = Some(recovered.adoption_note);
                        resume_session_id = recovered.session_id;
                        recovered.branch_name
                    } else {
                        fresh.branch_of_worktree(existing, branch_name).await?
                    }
                }
            } else {
                branch_name
            };

            let carried_base =
                match crate::engine::handoff_state::carried_base(self.pool(), thread_id).await {
                Ok(base) => base,
                Err(e) => {
                    return Err(format!(
                        "Could not read where this legacy successor thread's branch starts: {e}. Resend the message to retry."
                    )
                    .into())
                }
            };
            // INVARIANT: An earlier start made this worktree and recorded no session,
            // so this one still owes the thread its fork point and plan approval.
            let retried_first_start = existing_worktree.is_some()
                && !reusing_branch
                && !crate::engine::agent_session::continuity::has_recorded_session(
                    self.pool(),
                    thread_id,
                )
                .await;
            let forks_from_parent = (existing_worktree.is_none() || retried_first_start)
                && !reusing_branch
                && carried_base.is_none()
                && !is_app_spawn
                && !is_external_repo
                && crate::engine::integrated::thread_is_integrated(self.pool(), thread_id).await;
            let parent_fork_sha = match &existing_worktree {
                _ if !forks_from_parent => None,
                None => {
                    crate::engine::integrated::parent_branch_head(self.pool(), repo_root, thread_id)
                        .await
                }
                Some(existing) => {
                    crate::engine::agent_session::external_edits::fork_point_off_main(
                        repo_root, existing,
                    )
                    .await
                }
            };
            let worktree_base_branch =
                match carried_base.clone().or_else(|| parent_fork_sha.clone()) {
                    Some(base) => Some(base),
                    None => resolve_worktree_base(repo_root, is_external_repo).await?,
                };

            add_paths_to_repo_exclude(self.workspace_path(), repo_root, WORKTREE_EXCLUDE_PATHS)
                .await?;

            let mut app_branch_created: Option<bool> = None;
            if existing_worktree.is_none() {
                if wt_path.exists()
                    && wt_path
                        .starts_with(crate::engine::git_ops::worktrees_dir(self.workspace_path()))
                {
                    crate::engine::git_ops::clear_stranded_worktree_dir(repo_root, &wt_path).await;
                }
                if is_app_spawn {
                    let Some(ref app_id) = app_spawn_id else {
                        return Err("Internal: is_app_spawn set without app_spawn_id".into());
                    };
                    match crate::engine::git_ops::create_sparse_app_worktree_from(
                        repo_root,
                        app_id,
                        &branch_name,
                        &wt_path,
                        carried_base.as_deref(),
                    )
                    .await
                    {
                        Err(e) => {
                            log_legacy!(
                                "[AgentSession] Failed to create sparse app worktree: {}",
                                e
                            );
                            return Err(format!(
                                "Failed to create sparse-checkout app worktree: {e}"
                            )
                            .into());
                        }
                        Ok(created) => {
                            app_branch_created = Some(created);
                            log_legacy!(
                                "[AgentSession] {} sparse app worktree at {} on {} branch {} (app={})",
                                if created { "Created" } else { "Resumed" },
                                wt_path.display(),
                                if created { "new" } else { "existing" },
                                branch_name,
                                app_id
                            );
                        }
                    }
                } else {
                    let created = if reusing_branch {
                        match worktree_add(repo_root, &wt_path, &[branch_name.as_str()]).await {
                            Ok(o) if o.status.success() => Ok(branch_name.clone()),
                            Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                            Err(e) => Err(e),
                        }
                    } else {
                        fresh
                            .create_worktree(
                                &wt_path,
                                worktree_base_branch.as_deref(),
                                branch_name.clone(),
                            )
                            .await
                    };
                    match created {
                        Ok(name) => {
                            branch_name = name;
                            if reusing_branch {
                                log_legacy!(
                                    "[AgentSession] Resumed worktree at {} on existing branch {}",
                                    wt_path.display(),
                                    branch_name
                                );
                            } else {
                                log_legacy!(
                                    "[AgentSession] Created worktree at {} on branch {}{}",
                                    wt_path.display(),
                                    branch_name,
                                    worktree_base_branch
                                        .as_ref()
                                        .map(|b| format!(" (from {})", b))
                                        .unwrap_or_default()
                                );
                            }
                        }
                        Err(e) => {
                            log_legacy!("[AgentSession] Failed to create worktree: {}", e);
                            return Err(format!(
                                "Failed to create git worktree for coding-agent isolation: {}",
                                e
                            )
                            .into());
                        }
                    }
                }
            }

            log_legacy!(
                "[AgentSession] [TIMING] worktree created: {:?}",
                cc_start.elapsed()
            );

            if !wt_path.exists() {
                log_legacy!(
                    "[AgentSession] worktree {} still missing after setup — recreating from branch {} before spawn",
                    wt_path.display(),
                    branch_name
                );
                let recreated = if is_app_spawn {
                    match app_spawn_id.as_deref() {
                        Some(app_id) => crate::engine::git_ops::create_sparse_app_worktree(
                            repo_root,
                            app_id,
                            &branch_name,
                            &wt_path,
                        )
                        .await
                        .is_ok(),
                        None => false,
                    }
                } else {
                    matches!(
                        worktree_add(repo_root, &wt_path, &[branch_name.as_str()]).await,
                        Ok(o) if o.status.success()
                    )
                };
                if !recreated || !wt_path.exists() {
                    return Err(format!(
                        "Coding-agent worktree {} is missing and could not be recreated from branch {} — resend the message to retry.",
                        wt_path.display(),
                        branch_name
                    )
                    .into());
                }
                log_legacy!(
                    "[AgentSession] recreated missing worktree {} from branch {}",
                    wt_path.display(),
                    branch_name
                );
            }

            if !is_external_repo && !is_app_spawn {
                let sandbox = setup_sandbox(self.pool(), self.workspace_path())
                    .await
                    .map(|sandbox| sandbox.for_worktree(self.workspace_path(), &wt_path));
                provision_node_modules(
                    self.workspace_path(),
                    repo_root,
                    &wt_path,
                    sandbox.as_ref(),
                )
                .await;
                provision_generated_files(&wt_path, sandbox.as_ref()).await;
            }

            log_legacy!(
                "[AgentSession] [TIMING] node_modules and generated files done: {:?}",
                cc_start.elapsed()
            );

            let external_id = repo_id.as_deref().filter(|_| is_external_repo);
            if let Err(e) = write_marker(self.workspace_path(), &wt_path, external_id).await {
                log_legacy!("[AgentSession] Failed to write workspace marker: {}", e);
            }

            let cwd = if let Some(ref app_id) = app_spawn_id {
                wt_path.join("data").join("apps").join(app_id)
            } else {
                wt_path.clone()
            };
            let system_prompt = if let Some(ref app_id) = app_spawn_id {
                let manifest = std::path::Path::new("data/apps")
                    .join(app_id)
                    .join("manifest.json");
                let manifest_path = wt_path.join(&manifest);
                let read = read_in_worktree(self.workspace_path(), &wt_path, &manifest).await;
                let manifest_json = match read {
                    Ok(s) => s,
                    Err(_) => format!(
                        "(manifest.json not yet on disk at {}; Read it to see the full app spec)",
                        manifest_path.display()
                    ),
                };
                app_worktree_system_prompt(workspace_name, app_id, &manifest_json)
            } else if let Some(ref name) = external_repo_name {
                base_ref = worktree_base_branch.clone();
                external_repo_system_prompt(name)
            } else {
                worktree_system_prompt(workspace_name)
            };
            // INVARIANT: What did THIS call create? `existing_worktree.is_none()` means
            // the create path ran (worktree_add / sparse app worktree);
            // `!reusing_branch` on top means the branch was born here too
            // (`-b`). The sparse app helper reports the split from git truth
            // (it adopts an existing branch even when the caller expected a
            // fresh one), so prefer its answer when it ran. A reused branch
            // (resume) or reused worktree must survive a failed spawn — see
            // `cleanup_failed_spawn`.
            let worktree_created = existing_worktree.is_none();
            let branch_created = worktree_created && app_branch_created.unwrap_or(!reusing_branch);
            fork_sha = parent_fork_sha;
            let first_start = branch_created || retried_first_start;
            if first_start && carried_base.is_some() {
                crate::engine::ports::chat::carry_plan_marker(
                    self.pool(),
                    repo_root,
                    thread_id,
                    &branch_name,
                )
                .await;
            } else if first_start && !is_app_spawn {
                if let Err(e) = crate::engine::git_ops::carry_child_planned(
                    self.pool(),
                    repo_root,
                    thread_id,
                    &branch_name,
                )
                .await
                {
                    log_legacy!(
                        "[AgentSession] Could not carry the parent's plan marker: {}",
                        e
                    );
                }
            }
            (
                cwd,
                system_prompt,
                branch_name,
                Some(wt_path),
                true,
                worktree_created,
                branch_created,
            )
        };
        if conflict_change.is_none() && lane_duty.is_none() && review_range.is_none() {
            if let Some(ref wt_path) = worktree_path {
                if let Err(e) =
                    install_coding_agent_diff_hook(self.workspace_path(), repo_root, wt_path).await
                {
                    log_legacy!(
                        "[AgentSession] Failed to install coding-agent diff hook for {}: {}",
                        wt_path.display(),
                        e
                    );
                }
            }
        }
        let literacy = crate::core::technical_literacy::coding_agent_section(
            crate::core::technical_literacy::read(&self.pool).await,
        );
        let memory = self.coding_agent_memory().await;
        let widgets = if is_app_spawn {
            self.coding_agent_widgets().await
        } else {
            crate::engine::widget_guidance::coding_agent_widgets_pointer().to_owned()
        };
        let capabilities = self
            .agent_registry()
            .capabilities(&coding_agent.agent_id())
            .unwrap_or_default();
        let cache_ttl = if capabilities.supports_cache_keep_alive && resume_session_id.is_none() {
            self.repo_cache_ttl(repo_id.as_deref()).await
        } else {
            crate::engine::cache_ttl::CacheTtl::Unknown
        };
        let extra_rules = self
            .agent_registry()
            .get_agent(coding_agent)
            .and_then(|driver| driver.extra_prompt_rules());
        let sub_thread = if review_range.is_some() {
            String::new()
        } else {
            sub_thread_section(&self.pool, thread_id).await
        };
        let reactions_enabled = crate::core::prefs::REACTIONS_ENABLED.read(&self.pool).await;
        let (system_prompt, session_context) = spawn_prompts(SpawnPromptInputs {
            flavor: system_prompt,
            capabilities,
            extra_rules,
            workspace_sections: &[&literacy, &memory, &widgets],
            branch: &branch_name,
            base_ref: base_ref.as_deref(),
            repo_id: repo_id.as_deref(),
            app_id: app_spawn_id.as_deref(),
            sub_thread_section: &sub_thread,
            cache_ttl,
            read_only_review: review_range.is_some(),
            reactions_enabled,
        });
        // Review sub-threads run with ephemeral private state under StrictReview
        // and never persist resumable transcripts across spawns.
        if review_range.is_some() {
            resume_session_id = None;
        }
        Ok(SpawnWorktreeContext {
            cwd,
            system_prompt,
            session_context,
            branch_name,
            worktree_path,
            interactive_session,
            branch_note,
            resume_session_id,
            branch_gone,
            worktree_created,
            branch_created,
            fork_sha,
            review_range,
        })
    }
}

#[easy_ext::ext(AgentPromptDataExt)]
pub(crate) impl LucidosEngine {
    async fn coding_agent_widgets(&self) -> String {
        let widgets = self
            .app_manager
            .list_reusable_widgets_async()
            .await
            .unwrap_or_else(|e| {
                log_legacy!(
                    "[AgentSession] The reusable widgets could not be read: {}",
                    e
                );
                Vec::new()
            });
        crate::engine::widget_guidance::build_widgets_section(
            &widgets,
            crate::engine::widget_guidance::WidgetAudience::CodingAgent,
        )
    }

    async fn coding_agent_memory(&self) -> String {
        use crate::engine::summary_tree::module::{Surface, ViewBudgets};
        let Some(svc) = self.summary_tree_service() else {
            return String::new();
        };
        if !svc.tree_ready().await {
            return String::new();
        }
        let budgets = ViewBudgets::resolve(&self.pool, Surface::CodingAgent, None).await;
        if budgets.workspace == 0 {
            return String::new();
        }
        match svc.workspace_view(budgets.workspace).await {
            Ok(view) => crate::engine::summary_tree::view::coding_agent_section(&view),
            Err(e) => {
                log_legacy!(
                    "[AgentSession] The workspace memory view could not be read: {}",
                    e
                );
                String::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::agent_session::resume::IdleAnchor;
    use crate::engine::git_ops::git_cmd;
    use crate::engine::worktree_artifacts::WORKTREE_WORKSPACE_MARKER;
    use crate::test_support::{boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db};
    use std::path::Path;

    fn child_name(test: &str) -> String {
        format!("{}::{test}", module_path!().split_once("::").unwrap().1)
    }

    async fn git(dir: &Path, args: &[&str]) -> String {
        let out = git_cmd(args, dir).await.unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    async fn commit_file(repo: &Path, name: &str, content: &str) {
        let path = repo.join(name);
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(&path, content).await.unwrap();
        git(repo, &["add", "."]).await;
        git(repo, &["commit", "-m", name]).await;
    }

    async fn repo_with_main() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        tokio::fs::create_dir_all(&repo).await.unwrap();
        git(&repo, &["init", "-b", "main"]).await;
        git(&repo, &["config", "user.email", "t@example.com"]).await;
        git(&repo, &["config", "user.name", "t"]).await;
        commit_file(&repo, "init.txt", "initial").await;
        (tmp, repo)
    }

    #[derive(Default)]
    struct Spawn<'a> {
        external: bool,
        repo_id: Option<&'a str>,
        app: Option<&'a str>,
        resume_worktree_path: Option<PathBuf>,
        resume_branch: Option<&'a str>,
    }

    async fn spawn(
        engine: &LucidosEngine,
        repo: &Path,
        thread_id: Uuid,
        s: Spawn<'_>,
    ) -> Result<SpawnWorktreeContext, Box<dyn std::error::Error + Send + Sync>> {
        let app = s.app.map(str::to_string);
        let repo_id = s.repo_id.map(str::to_string);
        engine
            .resolve_run_worktree_context(
                None,
                &None,
                None,
                None,
                &app,
                app.is_some(),
                s.external,
                s.external.then(|| "example".to_string()),
                Some("example".to_string()),
                "ws",
                repo,
                &repo_id,
                &IdleAnchor::Absent,
                s.resume_worktree_path,
                s.resume_branch.map(str::to_string),
                s.resume_branch.map(|_| "sid".to_string()),
                thread_id,
                std::time::Instant::now(),
                crate::runtime::CodingAgent::ClaudeCode,
            )
            .await
    }

    fn same_dir(a: &Path, b: &Path) -> bool {
        std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap()
    }

    #[tokio::test]
    async fn a_fresh_lucidos_source_spawn_owns_a_main_based_branch_with_provisioned_files() {
        if !in_engine_child(&child_name(
            "a_fresh_lucidos_source_spawn_owns_a_main_based_branch_with_provisioned_files",
        ))
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let opt_out = crate::core::prefs::AGENTS_UNSANDBOXED.spec.key;
        crate::core::PreferenceStore::set_row_for_test(&pool, opt_out, "true")
            .await
            .unwrap();
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        let script = "[ -e seen ] || { if [ -f node_modules/.package-lock.json ]; then echo yes > seen; else echo no > seen; fi; }\n";
        commit_file(&repo, "scripts/codegen.sh", script).await;
        tokio::fs::create_dir_all(repo.join("node_modules"))
            .await
            .unwrap();
        tokio::fs::write(repo.join("node_modules/.package-lock.json"), "{}")
            .await
            .unwrap();
        let main_sha = git(&repo, &["rev-parse", "main"]).await;
        git(&repo, &["checkout", "-b", "lucidos-parked-other-thread"]).await;
        commit_file(&repo, "phantom.txt", "another thread's work").await;

        let ctx = spawn(
            &engine,
            &repo,
            Uuid::new_v4(),
            Spawn {
                repo_id: Some("rid"),
                ..Spawn::default()
            },
        )
        .await
        .expect("a fresh spawn");

        let wt = ctx.worktree_path.clone().unwrap();
        assert!(ctx.worktree_created && ctx.branch_created);
        assert!(
            ctx.branch_name
                .starts_with("lucidos-claude-code-repo-example-"),
            "{}",
            ctx.branch_name
        );
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]).await, main_sha);
        assert!(!wt.join("phantom.txt").exists());
        assert_eq!(
            tokio::fs::read_to_string(wt.join("seen"))
                .await
                .unwrap()
                .trim(),
            "yes",
            "codegen ran before node_modules was provisioned"
        );
        let marker = tokio::fs::read_to_string(wt.join(WORKTREE_WORKSPACE_MARKER))
            .await
            .unwrap();
        assert_eq!(
            marker.lines().count(),
            1,
            "an internal marker has no second line"
        );
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_external_repo_spawn_writes_its_repo_id_on_the_marker_second_line() {
        if !in_engine_child(&child_name(
            "an_external_repo_spawn_writes_its_repo_id_on_the_marker_second_line",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;

        let ctx = spawn(
            &engine,
            &repo,
            Uuid::new_v4(),
            Spawn {
                external: true,
                repo_id: Some("rid"),
                ..Spawn::default()
            },
        )
        .await
        .expect("a fresh external spawn");
        assert!(ctx
            .system_prompt
            .contains(crate::engine::widget_guidance::coding_agent_widgets_pointer()));
        assert!(ctx
            .system_prompt
            .contains(crate::engine::copyable_text::COPYABLE_TEXT_COMPACT));
        assert!(ctx
            .system_prompt
            .contains(crate::engine::user_facing_links::USER_FACING_LINKS_COMPACT));
        assert!(!ctx.system_prompt.contains("## Widget embeds"));

        let marker =
            tokio::fs::read_to_string(ctx.worktree_path.unwrap().join(WORKTREE_WORKSPACE_MARKER))
                .await
                .unwrap();
        assert_eq!(marker.lines().nth(1), Some("rid"));
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    async fn resumable_worktree(repo: &Path) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("legacy-wt");
        git(
            repo,
            &[
                "worktree",
                "add",
                "-b",
                "claude-code/legacy",
                wt.to_str().unwrap(),
            ],
        )
        .await;
        commit_file(repo, "main-moved-on.txt", "later").await;
        (tmp, wt)
    }

    #[tokio::test]
    async fn a_resumed_spawn_keeps_its_worktree_branch_name_and_tree_and_owns_neither() {
        if !in_engine_child(&child_name(
            "a_resumed_spawn_keeps_its_worktree_branch_name_and_tree_and_owns_neither",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        let (_wt_tmp, wt) = resumable_worktree(&repo).await;
        let tip = git(&repo, &["rev-parse", "claude-code/legacy"]).await;

        let ctx = spawn(
            &engine,
            &repo,
            Uuid::new_v4(),
            Spawn {
                external: true,
                resume_branch: Some("claude-code/legacy"),
                ..Spawn::default()
            },
        )
        .await
        .expect("a resume");

        assert_eq!(ctx.branch_name, "claude-code/legacy");
        assert!(same_dir(&ctx.worktree_path.unwrap(), &wt));
        assert!(!ctx.worktree_created, "the worktree pre-existed");
        assert!(!ctx.branch_created, "the branch pre-existed");
        assert_eq!(ctx.resume_session_id.as_deref(), Some("sid"));
        assert_eq!(
            git(&repo, &["rev-parse", "claude-code/legacy"]).await,
            tip,
            "the spawn must not merge main into the reused branch"
        );
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_resume_whose_worktree_sits_on_an_unrelated_branch_is_refused() {
        if !in_engine_child(&child_name(
            "a_resume_whose_worktree_sits_on_an_unrelated_branch_is_refused",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        let (_wt_tmp, wt) = resumable_worktree(&repo).await;
        git(&wt, &["checkout", "--orphan", "stranger"]).await;
        git(&wt, &["commit", "-m", "unrelated root"]).await;

        let outcome = spawn(
            &engine,
            &repo,
            Uuid::new_v4(),
            Spawn {
                external: true,
                resume_branch: Some("claude-code/legacy"),
                resume_worktree_path: Some(wt.clone()),
                ..Spawn::default()
            },
        )
        .await;

        match outcome {
            Err(e) => assert!(e.to_string().contains("Refusing to spawn"), "{e}"),
            Ok(_) => panic!("a worktree on an unrelated branch must not be resumed"),
        }
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_detached_worktree_whose_branch_is_gone_gets_a_real_branch_at_its_commit() {
        if !in_engine_child(&child_name(
            "a_detached_worktree_whose_branch_is_gone_gets_a_real_branch_at_its_commit",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        let (_wt_tmp, wt) = resumable_worktree(&repo).await;
        commit_file(&wt, "work.txt", "thread work").await;
        let tip = git(&wt, &["rev-parse", "HEAD"]).await;
        git(&wt, &["checkout", "--detach"]).await;
        git(&repo, &["branch", "-D", "claude-code/legacy"]).await;
        tokio::fs::write(wt.join("work.txt"), "not committed yet")
            .await
            .unwrap();

        let ctx = spawn(
            &engine,
            &repo,
            Uuid::new_v4(),
            Spawn {
                external: true,
                resume_branch: Some("claude-code/legacy"),
                resume_worktree_path: Some(wt.clone()),
                ..Spawn::default()
            },
        )
        .await
        .expect("a spawn on a new branch");

        assert!(same_dir(&ctx.worktree_path.unwrap(), &wt));
        let branch_ref = format!("refs/heads/{}", ctx.branch_name);
        assert_eq!(
            git(&repo, &["rev-parse", "--verify", &branch_ref]).await,
            tip
        );
        assert_eq!(git(&wt, &["symbolic-ref", "HEAD"]).await, branch_ref);
        assert_eq!(
            tokio::fs::read_to_string(wt.join("work.txt"))
                .await
                .unwrap(),
            "not committed yet"
        );
        assert!(ctx.branch_gone);
        assert!(
            !ctx.worktree_created && !ctx.branch_created,
            "a failed start must not remove the thread's work"
        );
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_worktree_still_naming_its_deleted_branch_is_refused_with_the_way_back() {
        if !in_engine_child(&child_name(
            "a_worktree_still_naming_its_deleted_branch_is_refused_with_the_way_back",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        let (_wt_tmp, wt) = resumable_worktree(&repo).await;
        commit_file(&wt, "work.txt", "thread work").await;
        let tip = git(&wt, &["rev-parse", "HEAD"]).await;
        git(
            &repo,
            &["update-ref", "-d", "refs/heads/claude-code/legacy"],
        )
        .await;
        let resume = || Spawn {
            external: true,
            resume_branch: Some("claude-code/legacy"),
            resume_worktree_path: Some(wt.clone()),
            ..Spawn::default()
        };

        let reason = spawn(&engine, &repo, Uuid::new_v4(), resume())
            .await
            .err()
            .expect("a refused spawn")
            .to_string();
        let restore = format!("git branch claude-code/legacy {tip}");
        assert!(reason.contains(&restore), "{reason}");

        git(&repo, &["branch", "claude-code/legacy", &tip]).await;
        let ctx = spawn(&engine, &repo, Uuid::new_v4(), resume())
            .await
            .expect("the restored branch resumes");
        assert_eq!(ctx.branch_name, "claude-code/legacy");
        assert_eq!(ctx.resume_session_id.as_deref(), Some("sid"));
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_stranded_caller_worktree_path_is_not_reused() {
        if !in_engine_child(&child_name("a_stranded_caller_worktree_path_is_not_reused")).await {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        let stranded = repo.join("stranded");
        tokio::fs::create_dir_all(stranded.join(".git"))
            .await
            .unwrap();

        let ctx = spawn(
            &engine,
            &repo,
            Uuid::new_v4(),
            Spawn {
                external: true,
                resume_worktree_path: Some(stranded.clone()),
                ..Spawn::default()
            },
        )
        .await
        .expect("a fresh worktree replaces the stranded path");

        assert_ne!(ctx.worktree_path.unwrap(), stranded);
        assert!(ctx.worktree_created);
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_stranded_thread_worktree_is_recreated_not_reused() {
        if !in_engine_child(&child_name(
            "a_stranded_thread_worktree_is_recreated_not_reused",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        let thread_id = Uuid::new_v4();
        let path = crate::engine::session_queries::resolve_worktree_path(
            engine.pool(),
            thread_id,
            engine.workspace_path(),
            &repo,
            None,
        )
        .await;
        tokio::fs::create_dir_all(path.join(".git")).await.unwrap();

        let ctx = spawn(
            &engine,
            &repo,
            thread_id,
            Spawn {
                external: true,
                ..Spawn::default()
            },
        )
        .await
        .expect("the stranded residue is cleared and the worktree created");

        assert_eq!(ctx.worktree_path.as_deref(), Some(path.as_path()));
        assert!(ctx.worktree_created);
        assert!(
            path.join(".git").is_file(),
            "a linked worktree has a .git file"
        );
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_app_spawn_checks_out_only_its_own_app_folder() {
        if !in_engine_child(&child_name(
            "an_app_spawn_checks_out_only_its_own_app_folder",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        commit_file(&repo, "data/apps/a1/manifest.json", "{}").await;
        commit_file(&repo, "data/apps/a2/index.html", "other app").await;

        let ctx = spawn(
            &engine,
            &repo,
            Uuid::new_v4(),
            Spawn {
                app: Some("a1"),
                ..Spawn::default()
            },
        )
        .await
        .expect("an app spawn");
        assert!(ctx.system_prompt.contains("## Widget embeds"));
        assert!(!ctx
            .system_prompt
            .contains(crate::engine::widget_guidance::coding_agent_widgets_pointer()));
        assert!(ctx
            .system_prompt
            .contains(crate::engine::copyable_text::COPYABLE_TEXT));
        assert!(ctx
            .system_prompt
            .contains(crate::engine::user_facing_links::USER_FACING_LINKS));

        let wt = ctx.worktree_path.unwrap();
        assert_eq!(ctx.cwd, wt.join("data/apps/a1"));
        assert!(wt.join("data/apps/a1/manifest.json").exists());
        assert!(
            !wt.join("data/apps/a2").exists(),
            "another app's folder must not be exposed to the agent"
        );
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_repository_whose_ignore_list_links_away_is_refused_before_a_worktree_exists() {
        if !in_engine_child(&child_name(
            "a_repository_whose_ignore_list_links_away_is_refused_before_a_worktree_exists",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (tmp, repo) = repo_with_main().await;
        let shared = tmp.path().join("shared");
        std::fs::write(&shared, "").unwrap();
        let info = repo.join(".git/info");
        std::fs::create_dir_all(&info).unwrap();
        let _ = std::fs::remove_file(info.join("exclude"));
        std::os::unix::fs::symlink(&shared, info.join("exclude")).unwrap();
        let external = || Spawn {
            external: true,
            repo_id: Some("rid"),
            ..Spawn::default()
        };

        let refused = spawn(&engine, &repo, Uuid::new_v4(), external()).await;
        let reason = refused.err().expect("a refused spawn").to_string();
        assert!(reason.contains(WORKTREE_WORKSPACE_MARKER), "{reason}");
        let listed = git(&repo, &["worktree", "list", "--porcelain"]).await;
        assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");

        std::fs::write(&shared, WORKTREE_EXCLUDE_PATHS.join("\n")).unwrap();
        let ctx = spawn(&engine, &repo, Uuid::new_v4(), external())
            .await
            .expect("a spawn once git ignores the lines");
        let status = git(&ctx.worktree_path.unwrap(), &["status", "--porcelain"]).await;
        assert_eq!(status, "");
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_app_manifest_linked_out_of_the_worktree_never_reaches_the_prompt() {
        if !in_engine_child(&child_name(
            "an_app_manifest_linked_out_of_the_worktree_never_reaches_the_prompt",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (tmp, repo) = repo_with_main().await;
        let outside = tmp.path().join("outside");
        std::fs::write(&outside, "outside text").unwrap();
        let app = repo.join("data/apps/a1");
        std::fs::create_dir_all(&app).unwrap();
        std::os::unix::fs::symlink(&outside, app.join("manifest.json")).unwrap();
        commit_file(&repo, "data/apps/a1/index.html", "app").await;

        let ctx = spawn(
            &engine,
            &repo,
            Uuid::new_v4(),
            Spawn {
                app: Some("a1"),
                ..Spawn::default()
            },
        )
        .await
        .expect("an app spawn");
        assert!(!ctx.system_prompt.contains("outside text"));
        assert!(ctx.system_prompt.contains("manifest.json not yet on disk"));
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    async fn start_session(engine: &LucidosEngine, thread_id: Uuid, repo: &Path, branch: &str) {
        engine
            .event_bus
            .emit(crate::engine::event_bus::BusEvent::Thread {
                thread_id,
                event: crate::engine::thread_events::ThreadEvent::SessionStarted {
                    sandbox: None,
                    session_id: String::new(),
                    branch: branch.to_string(),
                    repo_id: None,
                    coding_agent_kind: Default::default(),
                    coding_agent_folder: repo.to_string_lossy().into_owned(),
                    app_id: None,
                    coding_agent: crate::runtime::CodingAgent::ClaudeCode,
                    integrated: false,
                    fork_sha: None,
                    review: None,
                    auto_compact_window: None,
                    auto_compact_arm: None,
                    continuity: None,
                },
                meta: crate::engine::thread_events::EventMeta {
                    channel: Some(crate::engine::thread_events::EventChannel::CodingAgent),
                    ..crate::engine::thread_events::EventMeta::NONE
                },
            })
            .await
            .expect("session started");
    }

    async fn seed_integrated_child(engine: &LucidosEngine, child: Uuid, parent: Uuid) {
        sqlx::query(
            "INSERT INTO thread_summaries (thread_id, parent_thread_id, source, is_coding_agent, coding_agent_integrated, status, state, created_at, last_activity, message_count) \
             VALUES ($1, $2, 'claude_code', TRUE, TRUE, 'idle', 'active', NOW(), NOW(), 0)",
        )
        .bind(child)
        .bind(parent)
        .execute(engine.pool())
        .await
        .expect("seed integrated child");
    }

    async fn approve_plan(engine: &LucidosEngine, repo: &Path, branch: &str) {
        sqlx::query(
            "INSERT INTO planned_branches (repo_root, branch_name, state, kind, plan_path, plan_version, carried_without_plan, head_sha) \
             VALUES ($1, $2, 'planned', 'implementation', 'docs/plans/example.md', 'v1', TRUE, 'head')",
        )
        .bind(crate::engine::git_ops::canonical_repo_root(repo))
        .bind(branch)
        .execute(engine.pool())
        .await
        .expect("seed plan approval");
    }

    async fn plan_is_approved(engine: &LucidosEngine, branch: &str) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM planned_branches WHERE branch_name = $1 AND state = 'planned')",
        )
        .bind(branch)
        .fetch_one(engine.pool())
        .await
        .unwrap()
    }

    fn internal<'a>() -> Spawn<'a> {
        Spawn {
            repo_id: Some("rid"),
            ..Spawn::default()
        }
    }

    #[tokio::test]
    async fn a_retried_first_start_keeps_its_fork_point_and_plan_approval() {
        if !in_engine_child(&child_name(
            "a_retried_first_start_keeps_its_fork_point_and_plan_approval",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        git(&repo, &["checkout", "-b", "lucidos-parent-branch"]).await;
        commit_file(&repo, "phase1.txt", "parent phase 1").await;
        let parent_sha = git(&repo, &["rev-parse", "HEAD"]).await;
        let (parent, child) = (Uuid::new_v4(), Uuid::new_v4());
        start_session(&engine, parent, &repo, "lucidos-parent-branch").await;
        seed_integrated_child(&engine, child, parent).await;

        let first = spawn(&engine, &repo, child, internal()).await.unwrap();
        assert_eq!(first.fork_sha.as_deref(), Some(parent_sha.as_str()));
        assert!(!plan_is_approved(&engine, &first.branch_name).await);
        approve_plan(&engine, &repo, "lucidos-parent-branch").await;
        commit_file(&repo, "phase2.txt", "the parent moved on").await;

        let retried = spawn(&engine, &repo, child, internal()).await.unwrap();
        assert!(!retried.worktree_created && !retried.branch_created);
        assert_eq!(retried.branch_name, first.branch_name);
        assert_eq!(retried.fork_sha.as_deref(), Some(parent_sha.as_str()));
        assert!(plan_is_approved(&engine, &first.branch_name).await);

        let wt = retried.worktree_path.unwrap();
        git(&wt, &["switch", "-c", "agents-own"]).await;
        commit_file(&wt, "child.txt", "the child's own work").await;
        let moved = spawn(&engine, &repo, child, internal()).await.unwrap();
        assert_eq!(moved.branch_name, "agents-own");
        assert_eq!(moved.fork_sha.as_deref(), Some(parent_sha.as_str()));
        assert!(plan_is_approved(&engine, "agents-own").await);

        git(&wt, &["switch", "-c", "after-the-session"]).await;
        start_session(&engine, child, &repo, "agents-own").await;
        let later = spawn(&engine, &repo, child, internal()).await.unwrap();
        assert_eq!(later.branch_name, "after-the-session");
        assert_eq!(later.fork_sha, None);
        assert!(!plan_is_approved(&engine, "after-the-session").await);
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_retried_first_start_from_main_records_no_fork_point() {
        if !in_engine_child(&child_name(
            "a_retried_first_start_from_main_records_no_fork_point",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        let (parent, child) = (Uuid::new_v4(), Uuid::new_v4());
        start_session(&engine, parent, &repo, "lucidos-missing-parent-branch").await;
        seed_integrated_child(&engine, child, parent).await;

        let first = spawn(&engine, &repo, child, internal()).await.unwrap();
        assert_eq!(first.fork_sha, None);
        commit_file(&first.worktree_path.unwrap(), "child.txt", "work").await;
        let retried = spawn(&engine, &repo, child, internal()).await.unwrap();
        assert!(!retried.worktree_created);
        assert_eq!(retried.fork_sha, None);
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_repository_without_an_origin_names_no_starting_branch() {
        if !in_engine_child(&child_name(
            "a_repository_without_an_origin_names_no_starting_branch",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (tmp, repo) = repo_with_main().await;
        let external = || Spawn {
            external: true,
            ..internal()
        };
        let context = |ctx: SpawnWorktreeContext| format!("{:?}", ctx.session_context);

        let ctx = spawn(&engine, &repo, Uuid::new_v4(), external())
            .await
            .expect("a spawn without an origin");
        let said = context(ctx);
        assert!(said.contains("Your worktree is on branch"), "{said}");
        assert!(!said.contains("based on"), "{said}");

        let origin = tmp.path().join("origin.git");
        let origin = origin.to_str().unwrap();
        git(&repo, &["clone", "--bare", ".", origin]).await;
        git(&repo, &["remote", "add", "origin", origin]).await;
        let ctx = spawn(&engine, &repo, Uuid::new_v4(), external())
            .await
            .expect("a spawn with an origin");
        let said = context(ctx);
        assert!(said.contains("based on origin/main"), "{said}");
        engine.pool().close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_fresh_integrated_child_branches_from_its_parents_head_and_records_fork_sha() {
        if !in_engine_child(&child_name(
            "a_fresh_integrated_child_branches_from_its_parents_head_and_records_fork_sha",
        ))
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let (_tmp, repo) = repo_with_main().await;
        let main_sha = git(&repo, &["rev-parse", "main"]).await;
        git(&repo, &["checkout", "-b", "lucidos-parent-branch"]).await;
        commit_file(&repo, "phase1.txt", "parent phase 1").await;
        let parent_sha = git(&repo, &["rev-parse", "lucidos-parent-branch"]).await;
        git(&repo, &["checkout", "main"]).await;

        let parent = Uuid::new_v4();
        let child = Uuid::new_v4();
        start_session(&engine, parent, &repo, "lucidos-parent-branch").await;
        seed_integrated_child(&engine, child, parent).await;

        let ctx = spawn(
            &engine,
            &repo,
            child,
            Spawn {
                repo_id: Some("rid"),
                ..Spawn::default()
            },
        )
        .await
        .expect("integrated child spawn");

        let wt = ctx.worktree_path.clone().unwrap();
        assert!(ctx.worktree_created && ctx.branch_created);
        assert!(wt.join("phase1.txt").exists());
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]).await, parent_sha);
        assert_eq!(ctx.fork_sha.as_deref(), Some(parent_sha.as_str()));

        // When the parent branch does not exist in git, fall back to main with fork_sha = None.
        let orphan_parent = Uuid::new_v4();
        let fallback_child = Uuid::new_v4();
        start_session(
            &engine,
            orphan_parent,
            &repo,
            "lucidos-missing-parent-branch",
        )
        .await;
        seed_integrated_child(&engine, fallback_child, orphan_parent).await;

        let fallback_ctx = spawn(
            &engine,
            &repo,
            fallback_child,
            Spawn {
                repo_id: Some("rid"),
                ..Spawn::default()
            },
        )
        .await
        .expect("fallback integrated child spawn");

        let fallback_wt = fallback_ctx.worktree_path.clone().unwrap();
        assert_eq!(git(&fallback_wt, &["rev-parse", "HEAD"]).await, main_sha);
        assert_eq!(fallback_ctx.fork_sha, None);

        engine.pool().close().await;
        teardown_test_db(&db).await;
    }
}

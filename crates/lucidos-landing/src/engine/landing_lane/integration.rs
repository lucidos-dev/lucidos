//! A lane batch's *integration branch*: the lane worktree its lane thread
//! resolves in, the check a clean completion must pass, and the catch-up that
//! lands it.
//!
//! The branch starts at the batch's base. The lane thread merges each member
//! as its own landing merge. Landing then merges whatever reached `main`
//! meanwhile and fast-forwards `main` to the result, under the merge lock.

use super::landing::{
    approval, landing_merge_of, move_local_main, LandingMerge, MAX_PUSH_ATTEMPTS,
};
use super::landing_check::LandingCheckScope;
use super::LaneMember;
use crate::core::agent_sandbox::Sandbox;
use crate::core::event_hooks::{
    PendingEvent, LANE_CATCH_UP_COVERED_KEY, LANE_LANDING_REQUESTED_EVENT,
};
use crate::engine::event_bus::{AskedLaneLanding, HookRefusal};
use crate::engine::git_ops::{
    add_paths_to_repo_exclude, check_landing_writes, clear_stranded_worktree_dir,
    consume_harden_marker, consume_plan_marker, git_answer, git_answer_when_ok, git_cmd,
    has_unmerged_paths, landing_base, lane_branch_batch, parse_worktree_list, push_to_origin_main,
    worktree_add, worktree_current_branch, worktree_liveness, BaseRefusal, GitAnswer,
    HardenCertificate, HardenTier, LandingOrder, MainLocks, PushOutcome, LANE_BRANCH_PREFIX,
};
use crate::engine::source_trust::announce_lane_landing;
use crate::engine::thread_events::CodingAgentKind;
use crate::engine::worktree_artifacts::WORKTREE_EXCLUDE_PATHS;
use crate::engine::worktree_files::write_marker;
use crate::engine::worktree_removal::{
    remove_worktree_and_optionally_delete_branch, BranchDisposal,
};
use std::path::Path;
use uuid::Uuid;

/// The subject of the merge that brings `main` into the integration branch.
pub(crate) const CATCH_UP_SUBJECT: &str = "Catch up with main";

pub use crate::engine::ports::landing::LaneWorktree;

/// `git <args>` in `dir`, its trimmed stdout, or why it failed.
pub(super) async fn git_stdout(args: &[&str], dir: &Path) -> Result<String, String> {
    let out = git_cmd(args, dir).await?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Create the integration branch at `base_sha`, or keep the one a restart
/// left. Created as the batch opens. Opening the lane thread tries again when
/// that fails.
pub(crate) async fn create_lane_branch(
    repo_root: &Path,
    branch: &str,
    base_sha: &str,
) -> Result<(), String> {
    let refname = format!("refs/heads/{branch}");
    match git_answer(&["rev-parse", "--verify", "--quiet", &refname], repo_root).await {
        GitAnswer::Yes => Ok(()),
        GitAnswer::No => git_stdout(&["branch", branch, base_sha], repo_root)
            .await
            .map(|_| ()),
        GitAnswer::Unknown => Err(format!("could not read whether {branch} exists")),
    }
}

/// Give the batch its lane worktree on the integration branch. The tree is
/// made only when git confirms none lives there. A live or unknown tree is
/// kept with its work, unless git names another branch checked out in it. It
/// is tagged for this workspace, so orphan recovery finds a lane thread a
/// restart cut off. It also gets the main checkout's `node_modules` and the
/// cached generated files, for `/harden`'s frontend suites.
pub(crate) async fn ensure_lane_worktree(
    repo_root: &Path,
    workspace: &Path,
    lane: &LaneWorktree,
    base_sha: &str,
    sandbox: Option<&Sandbox>,
) -> Result<(), String> {
    add_paths_to_repo_exclude(workspace, repo_root, WORKTREE_EXCLUDE_PATHS).await?;
    match worktree_liveness(&lane.path).await {
        GitAnswer::No => {
            create_lane_branch(repo_root, &lane.branch, base_sha).await?;
            clear_stranded_worktree_dir(repo_root, &lane.path).await;
            match worktree_add(repo_root, &lane.path, &[lane.branch.as_str()]).await {
                Ok(o) if o.status.success() => {}
                Ok(o) => return Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                Err(e) => return Err(e),
            }
        }
        // A detached HEAD or an unanswered read is `None`, and keeps the tree.
        GitAnswer::Yes | GitAnswer::Unknown => {
            if let Some(other) = worktree_current_branch(&lane.path)
                .await
                .filter(|branch| *branch != lane.branch)
            {
                return Err(format!(
                    "the lane worktree has {other} checked out, not {}",
                    lane.branch
                ));
            }
        }
    }
    if let Err(e) = write_marker(workspace, &lane.path, None).await {
        log_legacy!(
            "[LandingLane] Failed to tag {} for this workspace: {}",
            lane.path.display(),
            e
        );
    }
    crate::engine::worktree_provision::link_node_modules(workspace, repo_root, &lane.path).await;
    // After node_modules: the SDK bundles build with its esbuild.
    let sandbox = sandbox.map(|sandbox| sandbox.for_worktree(workspace, &lane.path));
    crate::engine::worktree_provision::provision_generated_files(&lane.path, sandbox.as_ref())
        .await;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MissingMemberMerge {
    pub(crate) change_id: Uuid,
    pub(crate) snapshot_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DuplicateMemberMerge {
    pub(crate) change_id: Uuid,
    pub(crate) snapshot_sha: String,
    pub(crate) count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VerifyIntegrationError {
    DirtyWorktree(String),
    GitFailed(String),
    IncompleteMerges {
        missing: Vec<MissingMemberMerge>,
        duplicates: Vec<DuplicateMemberMerge>,
    },
}

impl VerifyIntegrationError {
    pub(crate) fn retryable_missing(&self) -> Option<&[MissingMemberMerge]> {
        match self {
            Self::IncompleteMerges {
                missing,
                duplicates,
            } if !missing.is_empty() && duplicates.is_empty() => Some(missing),
            _ => None,
        }
    }
}

impl std::fmt::Display for VerifyIntegrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DirtyWorktree(reason) | Self::GitFailed(reason) => f.write_str(reason),
            Self::IncompleteMerges {
                missing,
                duplicates,
            } => {
                let mut parts = Vec::with_capacity(missing.len() + duplicates.len());
                for item in missing {
                    parts.push(format!(
                        "change {} has no landing merge of {}",
                        item.change_id, item.snapshot_sha
                    ));
                }
                for item in duplicates {
                    parts.push(format!(
                        "change {} has {} landing merges, not one",
                        item.change_id, item.count
                    ));
                }
                f.write_str(&parts.join("; "))
            }
        }
    }
}

/// Check a clean lane-thread completion before the batch lands.
/// Rejects open merges, unmerged paths, and dirty tracked files.
/// Returns each member's landing merge in order, or collects every missing or
/// duplicate member.
pub(crate) async fn verify_integration(
    worktree: &Path,
    base_sha: &str,
    members: &[LaneMember],
) -> Result<Vec<(Uuid, LandingMerge)>, VerifyIntegrationError> {
    match git_answer(
        &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"],
        worktree,
    )
    .await
    {
        GitAnswer::No => {}
        GitAnswer::Yes => {
            return Err(VerifyIntegrationError::DirtyWorktree(
                "a merge is still in progress".into(),
            ))
        }
        GitAnswer::Unknown => {
            return Err(VerifyIntegrationError::GitFailed(
                "git could not say whether a merge is open".into(),
            ))
        }
    }
    match has_unmerged_paths(worktree).await {
        GitAnswer::No => {}
        GitAnswer::Yes => {
            return Err(VerifyIntegrationError::DirtyWorktree(
                "some files are still unmerged".into(),
            ))
        }
        GitAnswer::Unknown => {
            return Err(VerifyIntegrationError::GitFailed(
                "git could not list unmerged files".into(),
            ))
        }
    }
    let dirty = git_answer_when_ok(
        &["status", "--porcelain", "--untracked-files=no"],
        worktree,
        |o| !o.stdout.is_empty(),
    )
    .await;
    match dirty {
        GitAnswer::No => {}
        GitAnswer::Yes => {
            return Err(VerifyIntegrationError::DirtyWorktree(
                "the integration branch has uncommitted edits".into(),
            ))
        }
        GitAnswer::Unknown => {
            return Err(VerifyIntegrationError::GitFailed(
                "git could not read the worktree's status".into(),
            ))
        }
    }
    let range = format!("{base_sha}..HEAD");
    let line = git_stdout(
        &["rev-list", "--first-parent", "--parents", &range],
        worktree,
    )
    .await
    .map_err(VerifyIntegrationError::GitFailed)?;
    let mut merges = Vec::with_capacity(members.len());
    let mut missing = Vec::new();
    let mut duplicates = Vec::new();
    for member in members {
        let found: Vec<LandingMerge> = line
            .lines()
            .filter_map(|l| landing_merge_of(l, &member.snapshot_sha))
            .collect();
        match found.as_slice() {
            [merge] => merges.push((member.change_id, merge.clone())),
            [] => missing.push(MissingMemberMerge {
                change_id: member.change_id,
                snapshot_sha: member.snapshot_sha.clone(),
            }),
            more => duplicates.push(DuplicateMemberMerge {
                change_id: member.change_id,
                snapshot_sha: member.snapshot_sha.clone(),
                count: more.len(),
            }),
        }
    }
    if !missing.is_empty() || !duplicates.is_empty() {
        return Err(VerifyIntegrationError::IncompleteMerges {
            missing,
            duplicates,
        });
    }
    Ok(merges)
}

/// Exact catch-up facts computed after merging `main` into the integration branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatchUpFacts {
    pub(crate) before_sha: String,
    pub(crate) base_sha: String,
    pub(crate) disjoint_paths: bool,
    /// The main check covers the landing, and a disjoint catch-up passed the
    /// repository's landing check.
    pub(crate) covered: bool,
}

/// Context for asking `LaneLandingRequested` hooks and carrying a certificate
/// across a covered, disjoint catch-up.
pub(crate) struct LaneLandingContext<'a> {
    pub(crate) bus: &'a crate::engine::event_bus::EventBus,
    pub(crate) batch_id: Uuid,
    pub(crate) lane_thread_id: Uuid,
    pub(crate) branch: &'a str,
    pub(crate) member_snapshots: &'a [String],
    pub(crate) merges: &'a [(Uuid, LandingMerge)],
    pub(crate) covered: bool,
    pub(crate) landing_check: &'a LandingCheckScope,
}

pub(crate) fn lane_batch_pending_event(
    repo_root: &Path,
    ctx: &LaneLandingContext<'_>,
    commit_sha: &str,
    remote: bool,
    catch_up: Option<&CatchUpFacts>,
) -> PendingEvent {
    let mut payload = serde_json::json!({
        "repo_root": repo_root.to_string_lossy(),
        "branch_name": ctx.branch,
        "commit_sha": commit_sha,
        "is_lane_batch": true,
        "member_snapshots": ctx.member_snapshots,
        "remote": remote,
        "coding_agent_kind": CodingAgentKind::Lucidos.as_str(),
        "batch_id": ctx.batch_id.to_string(),
        "thread_id": ctx.lane_thread_id.to_string(),
    });
    if let (Some(facts), Some(obj)) = (catch_up, payload.as_object_mut()) {
        let mut catch_up_obj = serde_json::Map::new();
        catch_up_obj.insert("before_sha".to_string(), facts.before_sha.clone().into());
        catch_up_obj.insert("base_sha".to_string(), facts.base_sha.clone().into());
        catch_up_obj.insert("disjoint_paths".to_string(), facts.disjoint_paths.into());
        catch_up_obj.insert(LANE_CATCH_UP_COVERED_KEY.to_string(), facts.covered.into());
        obj.insert(
            "catch_up".to_string(),
            serde_json::Value::Object(catch_up_obj),
        );
    }
    PendingEvent {
        event_type: LANE_LANDING_REQUESTED_EVENT.to_string(),
        payload,
    }
}

async fn changed_paths(worktree: &Path, from: &str, to: &str) -> Result<Vec<Vec<u8>>, String> {
    let diff = git_cmd(
        &[
            "diff",
            "--no-renames",
            "--ignore-submodules=none",
            "--name-only",
            "-z",
            from,
            to,
            "--",
        ],
        worktree,
    )
    .await?;
    if !diff.status.success() {
        return Err(String::from_utf8_lossy(&diff.stderr).into_owned());
    }
    Ok(diff
        .stdout
        .split(|&byte| byte == 0)
        .filter(|p| !p.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

async fn disjoint_catch_up(
    worktree: &Path,
    before: &str,
    main: &str,
    head: &str,
    merges: &[(Uuid, LandingMerge)],
) -> Result<bool, String> {
    let parents = git_stdout(&["show", "-s", "--format=%P", head], worktree).await?;
    if !parents.split_whitespace().eq([before, main]) {
        return Ok(false);
    }
    let base = git_stdout(&["merge-base", "--all", before, main], worktree).await?;
    if base.lines().count() != 1 {
        return Ok(false);
    }
    let incoming: std::collections::HashSet<_> = changed_paths(worktree, &base, main)
        .await?
        .into_iter()
        .collect();
    let mut batch = changed_paths(worktree, &base, before).await?;
    for (_, merge) in merges {
        batch.extend(changed_paths(worktree, &merge.first_parent, &merge.merge_sha).await?);
    }
    Ok(batch.iter().all(|path| !incoming.contains(path)))
}

/// INVARIANT: A disjoint catch-up carries the certificate only once the repository's
/// landing check passes the caught-up head: disjoint paths can still break a
/// whole-tree invariant. `main` is the main side, the pre-catch-up head is
/// what the certificate covers.
async fn passes_landing_check(
    ctx: &LaneLandingContext<'_>,
    repo_root: &Path,
    main: &str,
    certified: &str,
    head: &str,
) -> bool {
    match ctx
        .landing_check
        .check(repo_root, main, certified, head)
        .await
        .failure()
    {
        None => true,
        Some(reason) => {
            log_legacy!(
                "[LandingLane] batch {} needs hardening again: {}",
                ctx.batch_id,
                reason
            );
            false
        }
    }
}

/// What landing the integration branch did.
#[derive(Debug)]
pub(crate) enum IntegrationLanding {
    /// No current full certification; a catch-up may have changed the head.
    NeedsHardening { caught_up: bool, head: String },
    /// An enforcing `LaneLandingRequested` hook refused this exact HEAD.
    HookRefused {
        caught_up: bool,
        head: String,
        refusal: HookRefusal,
    },
    /// `main` moved from `pre` to `post`.
    Landed {
        pre: String,
        post: String,
        asked: Option<AskedLaneLanding>,
    },
    /// `main` gained commits that conflict with the resolution. The catch-up
    /// merge was aborted and `main` did not move. `commits` summarize what
    /// `main` gained, one line each.
    CatchUpConflict {
        main_sha: String,
        commits: Vec<String>,
    },
    /// `origin` could not take the batch, so `main` did not move. The batch
    /// lands on a later try (ADR 0589). `attempted_tips` lists commit tips
    /// whose push outcome was ambiguous and may already be on `origin`.
    WaitingForOrigin {
        reason: String,
        attempted_tips: Vec<String>,
    },
}

impl PartialEq for IntegrationLanding {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::NeedsHardening {
                    caught_up: a,
                    head: b,
                },
                Self::NeedsHardening {
                    caught_up: c,
                    head: d,
                },
            ) => a == c && b == d,
            (
                Self::HookRefused {
                    caught_up: a,
                    head: b,
                    refusal: r1,
                },
                Self::HookRefused {
                    caught_up: c,
                    head: d,
                    refusal: r2,
                },
            ) => a == c && b == d && r1 == r2,
            (
                Self::Landed {
                    pre: a, post: b, ..
                },
                Self::Landed {
                    pre: c, post: d, ..
                },
            ) => a == c && b == d,
            (
                Self::CatchUpConflict {
                    main_sha: a,
                    commits: b,
                },
                Self::CatchUpConflict {
                    main_sha: c,
                    commits: d,
                },
            ) => a == c && b == d,
            (
                Self::WaitingForOrigin {
                    reason: a,
                    attempted_tips: at,
                },
                Self::WaitingForOrigin {
                    reason: b,
                    attempted_tips: bt,
                },
            ) => a == b && at == bt,
            _ => false,
        }
    }
}

const MAX_STALE_HOOK_RETRIES: usize = 4;

/// Land a verified integration branch. Preparing the exact HEAD, catching up
/// with `main`, and the final irreversible move run under `MAIN_LOCKS`.
/// `LaneLandingRequested` hook execution and observation always run outside
/// `MAIN_LOCKS`. If `main` or the integration HEAD moves while a hook runs,
/// the stale verdict is dropped. Catch-up facts are recomputed and hooks are
/// re-asked before moving `main`.
///
/// Origin-first, `main` means `origin/main`. The batch is fetched against,
/// pushed, and only then moves local `main`. A rejected push catches up again.
/// Local-first, the caller pushes after.
pub(crate) async fn land_integration(
    remote: &[&LaneMember],
    locks: &MainLocks,
    repo_root: &Path,
    order: &LandingOrder,
    worktree: &Path,
    certificate: Option<HardenCertificate>,
    context: Option<LaneLandingContext<'_>>,
) -> Result<IntegrationLanding, String> {
    let mut push_rejections = 0;
    let mut stale_retries = 0;
    let mut attempted_tips = Vec::new();
    loop {
        let hooks_armed = match context.as_ref() {
            Some(ctx) => ctx
                .bus
                .any_hooks_armed_on(LANE_LANDING_REQUESTED_EVENT)
                .await
                .unwrap_or(true),
            None => false,
        };
        let merge_lock = locks
            .lock_merge_named("landing_lane:land_integration")
            .await;
        let before = git_stdout(&["rev-parse", "HEAD"], worktree).await?;
        let effective_order = if remote.is_empty() {
            order
        } else {
            &LandingOrder::OriginFirst
        };
        if !certificate
            .as_ref()
            .is_some_and(|c| c.covers(&before, HardenTier::Full))
        {
            drop(merge_lock);
            if hooks_armed {
                if let Some(ctx) = context.as_ref() {
                    let pending =
                        lane_batch_pending_event(repo_root, ctx, &before, !remote.is_empty(), None);
                    ctx.bus
                        .observe_lane_landing_hooks(&pending, Some(ctx.lane_thread_id), true)
                        .await;
                }
            }
            return Ok(IntegrationLanding::NeedsHardening {
                caught_up: false,
                head: before,
            });
        }
        let base = match landing_base(repo_root, effective_order).await {
            Ok(base) => base,
            Err(BaseRefusal::MainUnreadable(e)) => return Err(e),
            Err(BaseRefusal::Origin(why)) => {
                return Ok(IntegrationLanding::WaitingForOrigin {
                    reason: why,
                    attempted_tips,
                })
            }
        };
        if let Some(ctx) = context.as_ref().filter(|_| base.base != base.local) {
            use crate::engine::event_bus::{BusEvent, SystemEvent};
            ctx.bus
                .emit(BusEvent::System(SystemEvent::LaneBatchBaseVerified {
                    batch_id: ctx.batch_id,
                    base_sha: base.base.clone(),
                }))
                .await
                .map_err(|e| format!("could not record the lane's verified origin base: {e}"))?;
        }
        if let Some(conflict) = catch_up(worktree, &base.base).await? {
            return Ok(conflict);
        }
        let head = git_stdout(&["rev-parse", "HEAD"], worktree).await?;
        let caught_up = head != before;
        // INVARIANT: Asked before the push. `origin` keeps what it was sent.
        if let Err(why) = check_landing_writes(repo_root, &base.base, &head).await {
            return Err(format!("Cannot merge: {why}"));
        }
        let catch_up_facts = if caught_up {
            let disjoint = match context.as_ref() {
                Some(ctx) => disjoint_catch_up(worktree, &before, &base.base, &head, ctx.merges)
                    .await
                    .unwrap_or(false),
                None => false,
            };
            let covered = match context.as_ref() {
                Some(ctx) if ctx.covered => {
                    !disjoint
                        || passes_landing_check(ctx, repo_root, &base.base, &before, &head).await
                }
                _ => false,
            };
            Some(CatchUpFacts {
                before_sha: before.clone(),
                base_sha: base.base.clone(),
                disjoint_paths: disjoint,
                covered,
            })
        } else {
            None
        };
        if catch_up_facts
            .as_ref()
            .is_some_and(|facts| !(facts.disjoint_paths && facts.covered))
        {
            drop(merge_lock);
            if hooks_armed {
                if let Some(ctx) = context.as_ref() {
                    let pending = lane_batch_pending_event(
                        repo_root,
                        ctx,
                        &head,
                        !remote.is_empty(),
                        catch_up_facts.as_ref(),
                    );
                    ctx.bus
                        .observe_lane_landing_hooks(&pending, Some(ctx.lane_thread_id), true)
                        .await;
                }
            }
            return Ok(IntegrationLanding::NeedsHardening {
                caught_up: true,
                head,
            });
        }

        let (merge_lock, base, asked) = if hooks_armed {
            let ctx = context.as_ref().expect("hooks_armed implies context");
            let pending = lane_batch_pending_event(
                repo_root,
                ctx,
                &head,
                !remote.is_empty(),
                catch_up_facts.as_ref(),
            );
            // INVARIANT: Release MAIN_LOCKS before running any hook execution,
            // choice, or observation path.
            drop(merge_lock);
            let asked = match ctx
                .bus
                .ask_lane_landing_hooks(pending, Some(ctx.lane_thread_id), Some(false))
                .await
            {
                Ok(asked) => asked,
                Err(refusal) => {
                    return Ok(IntegrationLanding::HookRefused {
                        caught_up,
                        head,
                        refusal,
                    });
                }
            };
            let merge_lock = locks
                .lock_merge_named("landing_lane:land_integration_commit")
                .await;
            let current_head = git_stdout(&["rev-parse", "HEAD"], worktree).await?;
            let current_base = match landing_base(repo_root, effective_order).await {
                Ok(base) => base,
                Err(BaseRefusal::MainUnreadable(e)) => {
                    drop(asked);
                    if caught_up && current_head == head {
                        let _ = git_stdout(&["reset", "--hard", &before], worktree).await;
                    }
                    return Err(e);
                }
                Err(BaseRefusal::Origin(why)) => {
                    drop(asked);
                    if caught_up && current_head == head {
                        let _ = git_stdout(&["reset", "--hard", &before], worktree).await;
                    }
                    return Ok(IntegrationLanding::WaitingForOrigin {
                        reason: why,
                        attempted_tips,
                    });
                }
            };
            if current_base.base != base.base || current_head != head {
                drop(asked);
                if caught_up && current_head == head {
                    if let Err(e) = git_stdout(&["reset", "--hard", &before], worktree).await {
                        return Err(format!(
                            "could not reset stale catch-up before re-evaluating landing hooks: {e}"
                        ));
                    }
                }
                stale_retries += 1;
                if stale_retries >= MAX_STALE_HOOK_RETRIES {
                    return Ok(IntegrationLanding::WaitingForOrigin {
                        reason:
                            "main or the integration branch kept moving while landing hooks ran"
                                .into(),
                        attempted_tips,
                    });
                }
                continue;
            }
            (merge_lock, current_base, Some(asked))
        } else {
            (merge_lock, base, None)
        };

        let approvals: Vec<_> = context
            .iter()
            .flat_map(|ctx| ctx.member_snapshots)
            .map(|snapshot| approval(snapshot, remote))
            .collect();
        let announced = announce_lane_landing(repo_root, &base.base, &head, &approvals).await;
        if !remote.is_empty() {
            match super::remote::land(repo_root, &head, remote).await {
                super::remote::RemoteLandOutcome::Landed => {}
                super::remote::RemoteLandOutcome::PreflightFailed(error) => {
                    announced.withdraw().await;
                    drop(asked);
                    if caught_up {
                        let _ = git_stdout(&["reset", "--hard", &before], worktree).await;
                    }
                    return Ok(IntegrationLanding::WaitingForOrigin {
                        reason: format!("could not push to origin: {error}"),
                        attempted_tips,
                    });
                }
                super::remote::RemoteLandOutcome::Rejected(error) => {
                    announced.withdraw().await;
                    drop(asked);
                    if caught_up {
                        let _ = git_stdout(&["reset", "--hard", &before], worktree).await;
                    }
                    push_rejections += 1;
                    if push_rejections >= MAX_PUSH_ATTEMPTS {
                        return Ok(IntegrationLanding::WaitingForOrigin {
                            reason: format!(
                                "origin/main kept moving, and {MAX_PUSH_ATTEMPTS} pushes in a row were refused: {error}"
                            ),
                            attempted_tips,
                        });
                    }
                    continue;
                }
                super::remote::RemoteLandOutcome::Refused(error) => {
                    drop(asked);
                    if caught_up {
                        let _ = git_stdout(&["reset", "--hard", &before], worktree).await;
                    }
                    return Ok(IntegrationLanding::WaitingForOrigin {
                        reason: format!("could not push to origin: {error}"),
                        attempted_tips,
                    });
                }
                super::remote::RemoteLandOutcome::PushAmbiguous(error) => {
                    // INVARIANT: The announced move and tip stay recorded because origin may
                    // already hold this commit even after the catch-up reset.
                    attempted_tips.push(head.clone());
                    drop(asked);
                    if caught_up {
                        let _ = git_stdout(&["reset", "--hard", &before], worktree).await;
                    }
                    return Ok(IntegrationLanding::WaitingForOrigin {
                        reason: format!("could not push to origin: {error}"),
                        attempted_tips,
                    });
                }
            }
        } else if base.origin.needs_push(&head) {
            match push_to_origin_main(repo_root, &head).await {
                PushOutcome::Pushed => {}
                PushOutcome::Rejected(e) => {
                    announced.withdraw().await;
                    drop(asked);
                    if caught_up {
                        let _ = git_stdout(&["reset", "--hard", &before], worktree).await;
                    }
                    push_rejections += 1;
                    if push_rejections >= MAX_PUSH_ATTEMPTS {
                        return Ok(IntegrationLanding::WaitingForOrigin {
                            reason: format!(
                                "origin/main kept moving, and {MAX_PUSH_ATTEMPTS} pushes in a row were refused: {e}"
                            ),
                            attempted_tips,
                        });
                    }
                    continue;
                }
                PushOutcome::Refused(e) => {
                    drop(asked);
                    if caught_up {
                        let _ = git_stdout(&["reset", "--hard", &before], worktree).await;
                    }
                    return Ok(IntegrationLanding::WaitingForOrigin {
                        reason: format!("could not push to origin: {e}"),
                        attempted_tips,
                    });
                }
                PushOutcome::Failed(e) => {
                    attempted_tips.push(head.clone());
                    drop(asked);
                    if caught_up {
                        let _ = git_stdout(&["reset", "--hard", &before], worktree).await;
                    }
                    return Ok(IntegrationLanding::WaitingForOrigin {
                        reason: format!("could not push to origin: {e}"),
                        attempted_tips,
                    });
                }
            }
        }
        if caught_up {
            if let Some(ctx) = context.as_ref() {
                if let Err(e) = crate::engine::git_ops::carry_harden_marker(
                    ctx.bus,
                    repo_root,
                    ctx.branch,
                    ctx.batch_id,
                    &before,
                    &head,
                )
                .await
                {
                    log_legacy!("[LandingLane] could not carry hardening: {}", e);
                    if !base.origin.origin_first() && remote.is_empty() {
                        announced.withdraw().await;
                        drop(asked);
                        return Ok(IntegrationLanding::NeedsHardening {
                            caught_up: true,
                            head,
                        });
                    }
                }
            }
        }
        if let Some(e) = move_local_main(locks, repo_root, &base, &head).await {
            announced.withdraw().await;
            drop(asked);
            return Err(e);
        }
        drop(merge_lock);
        return Ok(IntegrationLanding::Landed {
            pre: base.base,
            post: head,
            asked,
        });
    }
}

/// Merge `main` into the integration branch when the branch lacks it. `Some`
/// on a conflict, after aborting the merge.
async fn catch_up(worktree: &Path, main: &str) -> Result<Option<IntegrationLanding>, String> {
    match git_answer(&["merge-base", "--is-ancestor", main, "HEAD"], worktree).await {
        GitAnswer::Yes => Ok(None),
        GitAnswer::No => {
            let merged = git_cmd(
                &[
                    "merge",
                    "--no-ff",
                    "--no-edit",
                    "-m",
                    CATCH_UP_SUBJECT,
                    main,
                ],
                worktree,
            )
            .await?;
            if merged.status.success() {
                return Ok(None);
            }
            let range = format!("HEAD..{main}");
            let commits = git_stdout(&["log", "--format=%h %s", &range], worktree)
                .await
                .map(|log| log.lines().map(str::to_string).collect())
                .unwrap_or_default();
            if let Err(e) = git_stdout(&["merge", "--abort"], worktree).await {
                log_legacy!("[LandingLane] catch-up merge --abort: {}", e);
            }
            Ok(Some(IntegrationLanding::CatchUpConflict {
                main_sha: main.to_string(),
                commits,
            }))
        }
        GitAnswer::Unknown => {
            Err("git could not say whether the integration branch holds main".into())
        }
    }
}

/// `main` just before its last move, from its reflog. Recovery reads it to
/// report a landing a crash cut off. `None` when the reflog cannot say.
pub(crate) async fn main_before_last_move(repo_root: &Path) -> Option<String> {
    git_stdout(&["rev-parse", "--verify", "--quiet", "main@{1}"], repo_root)
        .await
        .ok()
        .filter(|sha| !sha.is_empty())
}

/// Remove the lane worktree and its branch. Both are the lane's own, made for
/// this batch, so a closed batch keeps neither. The tree moves aside before
/// it is deleted, like every worktree removal, and the cleanup worker
/// finishes a deletion that fails. Returns whether the branch is gone. Every
/// outcome is logged.
pub(crate) async fn remove_lane_worktree(repo_root: &Path, lane: &LaneWorktree) -> bool {
    if lane.path.exists() {
        // The branch goes with the tree only while the tree holds it. A lane
        // thread can check out another branch, which is not the lane's.
        let disposal =
            if worktree_current_branch(&lane.path).await.as_deref() == Some(lane.branch.as_str()) {
                BranchDisposal::Always
            } else {
                BranchDisposal::WhenMerged
            };
        match remove_worktree_and_optionally_delete_branch(&lane.path, None, disposal).await {
            Some(_) => log_legacy!(
                "[LandingLane] removed lane worktree {}",
                lane.path.display()
            ),
            None => log_legacy!(
                "[LandingLane] kept lane worktree {}: it could not be moved aside",
                lane.path.display()
            ),
        }
    }
    let refname = format!("refs/heads/{}", lane.branch);
    match git_answer(&["rev-parse", "--verify", "--quiet", &refname], repo_root).await {
        GitAnswer::No => return true,
        GitAnswer::Yes => {}
        GitAnswer::Unknown => {
            log_legacy!(
                "[LandingLane] could not read whether {} is gone",
                lane.branch
            );
            return false;
        }
    }
    match git_stdout(&["branch", "-D", &lane.branch], repo_root).await {
        Ok(_) => {
            log_legacy!("[LandingLane] deleted {}", lane.branch);
            true
        }
        Err(e) => {
            log_legacy!("[LandingLane] kept {}: {}", lane.branch, e);
            false
        }
    }
}

/// Retire a closed batch's lane worktree and branch, with the gate markers
/// its lane thread left on that branch. Returns whether the branch is gone.
pub(crate) async fn retire_lane_worktree(
    pool: &sqlx::PgPool,
    repo_root: &Path,
    lane: &LaneWorktree,
) -> bool {
    let gone = remove_lane_worktree(repo_root, lane).await;
    consume_harden_marker(pool, repo_root, &lane.branch).await;
    consume_plan_marker(pool, repo_root, &lane.branch).await;
    gone
}

/// The listed lane worktrees a restart retires: those of a closed batch this
/// workspace opened. Several workspaces can share one checkout, so a lane
/// branch this workspace never opened is another's, and is never touched.
pub(crate) fn closed_lanes_opened_here<'a>(
    listed: &'a [(Uuid, LaneWorktree)],
    opened_here: &'a std::collections::HashSet<Uuid>,
    open: Option<Uuid>,
) -> impl Iterator<Item = &'a LaneWorktree> {
    listed
        .iter()
        .filter(move |(batch_id, _)| opened_here.contains(batch_id) && Some(*batch_id) != open)
        .map(|(_, lane)| lane)
}

/// Every lane branch in the repo, each with the worktree that has it checked
/// out, else where its worktree would be. `Err` when git could not list them:
/// the caller then removes nothing.
pub(crate) async fn lane_worktrees(
    repo_root: &Path,
    workspace: &Path,
) -> Result<Vec<(Uuid, LaneWorktree)>, String> {
    let lane_refs = format!("refs/heads/{LANE_BRANCH_PREFIX}");
    let refs = git_stdout(
        &["for-each-ref", "--format=%(refname:short)", &lane_refs],
        repo_root,
    )
    .await?;
    let checked_out =
        parse_worktree_list(&git_stdout(&["worktree", "list", "--porcelain"], repo_root).await?);
    Ok(refs
        .lines()
        .filter_map(|branch| {
            let batch_id = lane_branch_batch(branch)?;
            let mut lane = LaneWorktree::of(workspace, batch_id);
            if let Some(path) = checked_out.get(branch) {
                lane.path = path.clone();
            }
            Some((batch_id, lane))
        })
        .collect())
}

#[cfg(test)]
#[path = "integration_tests.rs"]
mod tests;

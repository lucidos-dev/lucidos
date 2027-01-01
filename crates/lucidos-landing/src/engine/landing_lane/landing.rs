use super::landing_check::LandingCheckScope;
use crate::engine::git_ops::{
    branch_head_sha, check_landing_writes, ff_main_to_locked, git_answer, git_cmd, landing_base,
    push_to_origin_main, BaseRefusal, GitAnswer, LandingBase, LandingOrder, MainLocks, PushOutcome,
    ORIGIN_MAIN,
};
use crate::engine::source_trust::{announce_landing, AnnouncedMove, Approval};
use std::path::Path;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub(crate) struct LandingInput {
    pub(crate) change_id: Uuid,
    pub(crate) snapshot_sha: String,
    pub(crate) subject: String,
    pub(crate) body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LandingMerge {
    pub(crate) first_parent: String,
    pub(crate) merge_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LandingStep {
    Landed(LandingMerge),
    /// INVARIANT: Its snapshot is already in the tip's history, so there is nothing to
    /// merge. Carries its landing merge when an earlier pass made one: a push
    /// can land on `origin` and still report a failure.
    AlreadyOnMain(Option<LandingMerge>),
    SetAside,
    /// INVARIANT: It merged cleanly, but the repository's landing check failed the
    /// merge, so it resolves in a lane batch like a conflict.
    CheckFailed(String),
    /// It writes a path the sandbox protects, so it can never land here.
    Refused(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LandingChain {
    pub(crate) tip: String,
    pub(crate) steps: Vec<(Uuid, LandingStep)>,
}

impl LandingChain {
    pub(crate) fn lands_anything(&self) -> bool {
        self.steps
            .iter()
            .any(|(_, step)| matches!(step, LandingStep::Landed(_)))
    }
}

pub(crate) async fn build_landing_chain(
    repo_root: &Path,
    check: &LandingCheckScope,
    base: &str,
    inputs: &[LandingInput],
) -> LandingChain {
    let mut tip = base.to_string();
    let mut steps = Vec::with_capacity(inputs.len());
    for input in inputs {
        let step = land_one(repo_root, check, &tip, input).await;
        if let LandingStep::Landed(merge) = &step {
            tip = merge.merge_sha.clone();
        }
        steps.push((input.change_id, step));
    }
    LandingChain { tip, steps }
}

async fn land_one(
    repo_root: &Path,
    check: &LandingCheckScope,
    tip: &str,
    input: &LandingInput,
) -> LandingStep {
    let snapshot = input.snapshot_sha.as_str();
    match git_answer(&["merge-base", "--is-ancestor", snapshot, tip], repo_root).await {
        GitAnswer::Yes => {
            return LandingStep::AlreadyOnMain(earlier_landing(repo_root, input).await)
        }
        GitAnswer::No => {}
        GitAnswer::Unknown => return LandingStep::SetAside,
    }
    let Some(tree) = merged_tree(repo_root, tip, snapshot).await else {
        return LandingStep::SetAside;
    };
    if let Err(why) = check_landing_writes(repo_root, tip, &tree).await {
        return LandingStep::Refused(format!("Cannot merge: {why}"));
    }
    let commit = git_cmd(
        &[
            "commit-tree",
            &tree,
            "-p",
            tip,
            "-p",
            snapshot,
            "-m",
            &input.subject,
            "-m",
            &input.body,
        ],
        repo_root,
    )
    .await;
    match commit {
        Ok(o) if o.status.success() => {
            let merge_sha = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if merge_sha.is_empty() {
                return LandingStep::SetAside;
            }
            if let Some(reason) = check
                .check(repo_root, tip, snapshot, &merge_sha)
                .await
                .failure()
            {
                return LandingStep::CheckFailed(reason);
            }
            LandingStep::Landed(LandingMerge {
                first_parent: tip.to_string(),
                merge_sha,
            })
        }
        Ok(o) => {
            log_legacy!(
                "[LandingLane] commit-tree for {} failed: {}",
                input.change_id,
                String::from_utf8_lossy(&o.stderr).trim()
            );
            LandingStep::SetAside
        }
        Err(e) => {
            log_legacy!(
                "[LandingLane] commit-tree for {} failed: {}",
                input.change_id,
                e
            );
            LandingStep::SetAside
        }
    }
}

async fn earlier_landing(repo_root: &Path, input: &LandingInput) -> Option<LandingMerge> {
    find_landing_merge(repo_root, &input.snapshot_sha)
        .await
        .unwrap_or_else(|e| {
            log_legacy!(
                "[LandingLane] could not look up the landing merge of {}: {}",
                input.change_id,
                e
            );
            None
        })
}

async fn merged_tree(repo_root: &Path, ours: &str, theirs: &str) -> Option<String> {
    let out = git_cmd(
        &["merge-tree", "--write-tree", "--no-messages", ours, theirs],
        repo_root,
    )
    .await
    .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|tree| !tree.is_empty())
        .map(str::to_string)
}

#[derive(Debug)]
pub(crate) struct Publication {
    pub(crate) base: String,
    pub(crate) chain: LandingChain,
    pub(crate) failed: Option<String>,
}

impl Publication {
    pub(crate) fn main_now(&self) -> &str {
        if self.moved_main() {
            &self.chain.tip
        } else {
            &self.base
        }
    }

    pub(crate) fn moved_main(&self) -> bool {
        self.failed.is_none() && self.chain.lands_anything()
    }
}

#[derive(Debug)]
pub(crate) enum CleanPass {
    Published(Publication),
    WaitingForOrigin {
        reason: String,
        attempted_pushes: Vec<(String, Vec<Uuid>)>,
    },
}

pub(super) const MAX_PUSH_ATTEMPTS: usize = 3;

pub(crate) async fn publish_clean_pass(
    remote: &[&super::LaneMember],
    locks: &MainLocks,
    repo_root: &Path,
    check: &LandingCheckScope,
    order: &LandingOrder,
    inputs: &[LandingInput],
) -> Result<CleanPass, String> {
    let _merge = locks
        .lock_merge_named("landing_lane:publish_clean_pass")
        .await;
    let mut rejected = String::new();
    let mut attempted_pushes = Vec::new();
    for _ in 0..MAX_PUSH_ATTEMPTS {
        let order = if remote.is_empty() {
            order
        } else {
            &LandingOrder::OriginFirst
        };
        let base = match landing_base(repo_root, order).await {
            Ok(base) => base,
            Err(BaseRefusal::MainUnreadable(e)) => return Err(e),
            Err(BaseRefusal::Origin(why)) => {
                return Ok(CleanPass::WaitingForOrigin {
                    reason: why,
                    attempted_pushes,
                })
            }
        };
        let chain = build_landing_chain(repo_root, check, &base.base, inputs).await;
        let landed_ids: Vec<Uuid> = chain
            .steps
            .iter()
            .filter_map(|(id, step)| {
                matches!(step, LandingStep::Landed(_) | LandingStep::AlreadyOnMain(_))
                    .then_some(*id)
            })
            .collect();
        let landed: Vec<_> = remote
            .iter()
            .copied()
            .filter(|member| landed_ids.contains(&member.change_id))
            .collect();
        let announced = announce_chain(repo_root, &base.base, &chain, inputs, remote).await;
        if !landed.is_empty() {
            match super::remote::land(repo_root, &chain.tip, &landed).await {
                super::remote::RemoteLandOutcome::Landed => {}
                super::remote::RemoteLandOutcome::PreflightFailed(error) => {
                    announced.withdraw().await;
                    return Ok(CleanPass::WaitingForOrigin {
                        reason: format!("could not push to origin: {error}"),
                        attempted_pushes,
                    });
                }
                super::remote::RemoteLandOutcome::Rejected(error) => {
                    announced.withdraw().await;
                    rejected = error;
                    continue;
                }
                super::remote::RemoteLandOutcome::Refused(error) => {
                    return Ok(CleanPass::WaitingForOrigin {
                        reason: format!("could not push to origin: {error}"),
                        attempted_pushes,
                    });
                }
                super::remote::RemoteLandOutcome::PushAmbiguous(error) => {
                    // INVARIANT: The announced move and push stay recorded because origin
                    // may already hold this commit.
                    attempted_pushes.push((chain.tip.clone(), landed_ids));
                    return Ok(CleanPass::WaitingForOrigin {
                        reason: format!("could not push to origin: {error}"),
                        attempted_pushes,
                    });
                }
            }
        } else if base.origin.needs_push(&chain.tip) {
            match push_to_origin_main(repo_root, &chain.tip).await {
                PushOutcome::Pushed => {}
                PushOutcome::Rejected(e) => {
                    announced.withdraw().await;
                    rejected = e;
                    continue;
                }
                PushOutcome::Refused(e) => {
                    return Ok(CleanPass::WaitingForOrigin {
                        reason: format!("could not push to origin: {e}"),
                        attempted_pushes,
                    })
                }
                PushOutcome::Failed(e) => {
                    attempted_pushes.push((chain.tip.clone(), landed_ids));
                    return Ok(CleanPass::WaitingForOrigin {
                        reason: format!("could not push to origin: {e}"),
                        attempted_pushes,
                    });
                }
            }
        }
        let failed = move_local_main(locks, repo_root, &base, &chain.tip).await;
        if failed.is_some() {
            announced.withdraw().await;
        }
        return Ok(CleanPass::Published(Publication {
            base: base.base,
            chain,
            failed,
        }));
    }
    Ok(CleanPass::WaitingForOrigin {
        reason: format!(
            "origin/main kept moving, and {MAX_PUSH_ATTEMPTS} pushes in a row were refused: {rejected}"
        ),
        attempted_pushes,
    })
}

async fn announce_chain(
    repo_root: &Path,
    base: &str,
    chain: &LandingChain,
    inputs: &[LandingInput],
    remote: &[&super::LaneMember],
) -> AnnouncedMove {
    let landed: Vec<Approval<'_>> = inputs
        .iter()
        .zip(&chain.steps)
        .filter(|(_, (_, step))| matches!(step, LandingStep::Landed(_)))
        .map(|(input, _)| approval(&input.snapshot_sha, remote))
        .collect();
    announce_landing(repo_root, base, &chain.tip, &landed).await
}

/// The Apply behind `snapshot`: another host accepted it when it came from
/// origin's queue.
pub(super) fn approval<'a>(snapshot: &'a str, remote: &[&super::LaneMember]) -> Approval<'a> {
    Approval {
        snapshot,
        queued_as: remote
            .iter()
            .find(|member| member.snapshot_sha == snapshot)
            .map(|member| member.change_id),
    }
}

pub(super) async fn move_local_main(
    locks: &MainLocks,
    repo_root: &Path,
    base: &LandingBase,
    tip: &str,
) -> Option<String> {
    if tip == base.local {
        return None;
    }
    let held = locks.lock_repo_named("landing_lane:move_local_main").await;
    let moved = ff_main_to_locked(&held, repo_root, tip, &base.local).await;
    match moved {
        Ok(_) => None,
        Err(e) if branch_head_sha(repo_root, "main").await.as_deref() == Some(tip) => {
            log_legacy!("[LandingLane] main moved to {} but: {}", tip, e);
            None
        }
        // INVARIANT: `origin` holds the landing, so it happened. Local `main` follows
        // on the next pass.
        Err(e) if base.origin.origin_first() => {
            log_legacy!(
                "[LandingLane] origin/main is at {} but local main is not: {}",
                tip,
                e
            );
            None
        }
        Err(e) => Some(e.to_string()),
    }
}

const LANDING_SEARCH_DEPTH: &str = "2000";

/// INVARIANT: The landing merge on `main`'s first-parent line whose second parent is
/// `snapshot`, for a crash between moving `main` and announcing the landing,
/// and for a push whose answer was lost.
/// `origin/main` is searched too: a crash can fall between the push and the
/// local move. `Err` when git could not answer: recovery then leaves the
/// change queued.
pub(crate) async fn find_landing_merge(
    repo_root: &Path,
    snapshot: &str,
) -> Result<Option<LandingMerge>, String> {
    let mut args = vec![
        "rev-list",
        "--first-parent",
        "--merges",
        "--parents",
        "-n",
        LANDING_SEARCH_DEPTH,
        "main",
    ];
    if branch_head_sha(repo_root, ORIGIN_MAIN).await.is_some() {
        args.push(ORIGIN_MAIN);
    }
    let out = git_cmd(&args, repo_root).await?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| landing_merge_of(line, snapshot)))
}

pub(super) fn landing_merge_of(line: &str, snapshot: &str) -> Option<LandingMerge> {
    let mut shas = line.split_whitespace();
    let merge_sha = shas.next()?;
    let first_parent = shas.next()?;
    (shas.next()? == snapshot).then(|| LandingMerge {
        first_parent: first_parent.to_string(),
        merge_sha: merge_sha.to_string(),
    })
}

#[cfg(test)]
impl CleanPass {
    pub(crate) fn published(self) -> Publication {
        match self {
            CleanPass::Published(publication) => publication,
            CleanPass::WaitingForOrigin { reason, .. } => {
                panic!("the pass waits for origin: {reason}")
            }
        }
    }
}

#[cfg(test)]
#[path = "landing_tests.rs"]
mod tests;

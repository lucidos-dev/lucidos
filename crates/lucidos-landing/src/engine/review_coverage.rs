use crate::engine::git_ops::{
    git_cmd, lane_branch_batch, CoverageLink, CoverageState, RefFacts, ReviewCoverage,
};
use crate::engine::integrated::BRANCH_THREAD;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use uuid::Uuid;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(sqlx::FromRow)]
struct Verdict {
    event_id: Uuid,
    base: String,
    head: String,
}

pub async fn review_coverage(
    pool: &sqlx::PgPool,
    repo: &Path,
    branch: &str,
    head: &str,
    cycle: Option<&str>,
    certified: &[String],
    fast_fork: Option<&str>,
) -> ReviewCoverage {
    let cycle = cycle.unwrap_or("harden");
    let verdicts = sqlx::query_as::<_, Verdict>(&format!(
        "WITH RECURSIVE lineage AS ( \
            SELECT thread_id, successor_of FROM ({BRANCH_THREAD}) owner \
            UNION SELECT p.thread_id, p.successor_of FROM thread_summaries p \
                JOIN lineage l ON p.thread_id = l.successor_of \
         ) SELECT e.id AS event_id, e.payload->'data'->>'base_sha' AS base, \
                  e.payload->'data'->>'head_sha' AS head \
           FROM events e JOIN lineage l ON e.aggregate_id = l.thread_id::text \
          WHERE e.aggregate = 'review' AND e.event_type = 'ReviewVerdictRecorded' \
            AND e.payload->'data'->>'cycle' = $2 AND $2 NOT IN ('plan', '') \
            AND e.payload->'data'->'verdict'->>'status' = 'reviewed' \
          ORDER BY e.sequence DESC"
    ))
    .bind(branch)
    .bind(cycle)
    .fetch_all(pool)
    .await;
    // Only the lane knows which fetched tip it verified. A tracking ref alone is not evidence.
    let batch_base = match lane_branch_batch(branch) {
        Some(batch) => {
            sqlx::query_scalar::<_, String>(
                "SELECT payload->'data'->>'base_sha' FROM events \
             WHERE aggregate = 'landing_lane' AND aggregate_id = $1 \
               AND event_type IN ('LaneBatchStarted', 'LaneBatchBaseVerified') \
             ORDER BY sequence DESC LIMIT 1",
            )
            .bind(batch.to_string())
            .fetch_optional(pool)
            .await
        }
        None => Ok(None),
    };
    let (verdicts, batch_base) = match (verdicts, batch_base) {
        (Ok(verdicts), Ok(base)) => (verdicts, base),
        (Err(e), _) | (_, Err(e)) => {
            crate::log_legacy!("[ReviewCoverage] evidence: {e}");
            return ReviewCoverage::unknown(head, "Could not read review evidence");
        }
    };
    walk_from_landing_base(
        repo,
        head,
        &verdicts,
        certified,
        batch_base.as_deref(),
        fast_fork,
    )
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!("[ReviewCoverage] Git: {e}");
        ReviewCoverage::unknown(head, "Could not verify Git history")
    })
}

fn exact_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn merge_base(repo: &Path, base: &str, head: &str) -> Result<String, BoxError> {
    let out = git_cmd(&["--no-replace-objects", "merge-base", base, head], repo).await?;
    let sha = String::from_utf8(out.stdout)?.trim().to_owned();
    if !out.status.success() || !exact_sha(&sha) {
        return Err("could not resolve effective review base".into());
    }
    Ok(sha)
}

struct Commit<'a> {
    tree: &'a str,
    parents: Vec<&'a str>,
    proof: Option<Proof>,
}

enum Proof {
    Upstream,
    Verdict(Uuid, String),
    Empty,
    Merge(Option<String>),
}

type History<'a> = HashMap<&'a str, Commit<'a>>;

// INVARIANT: Call only for a known strict ancestor of the current commit. In reverse
// topological order the only ancestors outside the walk are upstream of its boundary.
fn covered(history: &History<'_>, ancestor: &str) -> bool {
    history
        .get(ancestor)
        .is_none_or(|node| node.proof.is_some())
}

async fn inherited_proof(
    repo: &Path,
    history: &History<'_>,
    commit: &Commit<'_>,
    certified: &[String],
) -> Result<Option<Proof>, BoxError> {
    let Some(first) = commit.parents.first().and_then(|p| history.get(p)) else {
        return Ok(None);
    };
    if first.proof.is_none() {
        return Ok(None);
    }
    if commit.parents.len() == 1 && first.tree == commit.tree {
        return Ok(Some(Proof::Empty));
    }
    let [left, right] = commit.parents.as_slice() else {
        return Ok(None);
    };
    let upstream = history
        .get(right)
        .is_some_and(|c| matches!(c.proof, Some(Proof::Upstream)));
    let mut fork = None;
    if !upstream && !certified.iter().any(|h| h == right) {
        for range in certified {
            let Some((base, tip)) = range.split_once("..") else {
                continue;
            };
            if tip == *right
                && exact_sha(base)
                && base != tip
                && merge_base(repo, base, tip).await? == base
                && covered(history, base)
            {
                fork = Some(base.to_owned());
                break;
            }
        }
        if fork.is_none() {
            return Ok(None);
        }
    }
    let out = git_cmd(
        &[
            "--no-replace-objects",
            "merge-tree",
            "--write-tree",
            left,
            right,
        ],
        repo,
    )
    .await?;
    match out.status.code() {
        Some(0) => {
            let tree = String::from_utf8(out.stdout)?;
            Ok((tree.trim() == commit.tree).then_some(Proof::Merge(fork)))
        }
        Some(1) => Ok(None),
        _ => Err("could not reconstruct merge".into()),
    }
}

fn proof_links(history: &History<'_>, start: Option<&str>) -> Vec<CoverageLink> {
    let mut links = Vec::new();
    let mut pending: Vec<_> = start.into_iter().collect();
    let mut seen = HashSet::new();
    while let Some(sha) = pending.pop() {
        if !seen.insert(sha) {
            continue;
        }
        let (rule, event_id) = match history.get(sha).and_then(|c| c.proof.as_ref()) {
            Some(Proof::Verdict(id, base)) => {
                pending.push(base);
                ("verdict", Some(*id))
            }
            Some(Proof::Merge(fork)) => {
                pending.push(history[sha].parents[0]);
                pending.extend(fork.as_deref());
                ("clean-merge", None)
            }
            Some(Proof::Empty) => {
                pending.push(history[sha].parents[0]);
                ("empty", None)
            }
            _ => ("upstream", None),
        };
        links.push(CoverageLink {
            rule: rule.into(),
            sha: sha.into(),
            event_id,
        });
    }
    links
}

async fn walk_from_landing_base(
    repo: &Path,
    head: &str,
    verdicts: &[Verdict],
    certified: &[String],
    batch_base: Option<&str>,
    fast_fork: Option<&str>,
) -> Result<ReviewCoverage, BoxError> {
    if !exact_sha(head) {
        return Err("expected a full commit id".into());
    }
    let refs = RefFacts::read(repo).await;
    let local = refs.local("main").ok_or("missing local main")?;
    let mut tip = local;
    if let Some(base) = batch_base.filter(|base| *base != local) {
        if !exact_sha(base) || base.len() != local.len() {
            return Err("invalid lane base".into());
        }
        let common = merge_base(repo, local, base).await?;
        if common == local {
            tip = base;
        } else if common != base {
            return Err("lane base diverged from main".into());
        }
    }
    if let Some(fork) = fast_fork {
        if !exact_sha(fork)
            || fork.len() != local.len()
            || merge_base(repo, fork, head).await? != fork
        {
            return Err("invalid integrated fork".into());
        }
    }
    if head.len() != tip.len() {
        return Err("commit id does not match repository format".into());
    }
    let out = git_cmd(
        &[
            "--no-replace-objects",
            "rev-list",
            "--boundary",
            "--topo-order",
            "--reverse",
            "--no-commit-header",
            "--format=%m%H %T %P",
            head,
            &format!("^{tip}"),
            &format!("^{}", fast_fork.unwrap_or(tip)),
            "--",
        ],
        repo,
    )
    .await?;
    if !out.status.success() {
        return Err("could not walk branch history".into());
    }
    let rows = String::from_utf8(out.stdout)?;
    let mut history = History::new();
    let mut probe_error = None;
    for row in rows.lines() {
        let mut fields = row.split_ascii_whitespace();
        let marked = fields.next().ok_or("missing commit")?;
        let sha = marked
            .strip_prefix(['-', '>'])
            .ok_or("unexpected boundary")?;
        let mut commit = Commit {
            tree: fields.next().ok_or("missing tree")?,
            parents: fields.collect(),
            proof: None,
        };
        if marked.starts_with('-') {
            commit.proof = Some(Proof::Upstream);
        } else {
            for v in verdicts
                .iter()
                .filter(|v| v.head == sha && exact_sha(&v.base))
            {
                match merge_base(repo, &v.base, sha).await {
                    Ok(base) if base != sha && covered(&history, &base) => {
                        commit.proof = Some(Proof::Verdict(v.event_id, base));
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => probe_error = Some(e),
                }
            }
        }
        if commit.proof.is_none() {
            match inherited_proof(repo, &history, &commit, certified).await {
                Ok(proof) => commit.proof = proof,
                Err(e) => probe_error = Some(e),
            }
        }
        history.insert(sha, commit);
    }
    // rev-list also returns an empty list for a blob or tree. Verify the commit itself.
    if history.is_empty() && fast_fork != Some(head) && merge_base(repo, head, tip).await? != head {
        return Err("could not verify upstream commit".into());
    }
    let mut cursor = Some(head);
    while let Some(sha) = cursor.filter(|_| !history.is_empty()) {
        let node = history.get(sha).ok_or("incomplete first-parent history")?;
        if node.proof.is_some() {
            break;
        }
        cursor = node.parents.first().copied();
    }
    let (state, reason) = if cursor == Some(head) {
        (CoverageState::Covered, "Review covers this commit")
    } else if let Some(error) = probe_error {
        // A failed probe cannot prove anything, but a later independent proof can supersede it.
        return Err(error);
    } else {
        (
            CoverageState::Uncovered,
            "Independent review does not cover this commit",
        )
    };
    Ok(ReviewCoverage {
        state,
        head_sha: head.into(),
        covered_head: cursor.map(str::to_owned),
        reason: reason.into(),
        links: proof_links(&history, cursor),
    })
}

#[cfg(test)]
#[path = "review_coverage_tests.rs"]
mod tests;

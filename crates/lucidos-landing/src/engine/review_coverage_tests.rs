use super::*;
use crate::engine::git_ops::common::{git_ok, make_test_repo};

async fn walk(
    repo: &Path,
    head: &str,
    verdicts: &[Verdict],
    certified: &[String],
) -> Result<ReviewCoverage, BoxError> {
    walk_from_landing_base(repo, head, verdicts, certified, None, None).await
}

async fn commit(repo: &Path, name: &str) -> String {
    tokio::fs::write(repo.join(name), name).await.unwrap();
    git_ok(repo, &["add", name]).await;
    git_ok(repo, &["commit", "-m", name]).await;
    git_ok(repo, &["rev-parse", "HEAD"]).await
}

fn verdict(base: &str, head: &str) -> Verdict {
    Verdict {
        event_id: Uuid::new_v4(),
        base: base.into(),
        head: head.into(),
    }
}

#[tokio::test]
async fn independent_full_proof_survives_a_pruned_old_review_base() {
    let (_tmp, repo) = make_test_repo().await;
    let base = git_ok(&repo, &["rev-parse", "main"]).await;
    git_ok(&repo, &["checkout", "-b", "topic"]).await;
    let a = commit(&repo, "a").await;
    let b = commit(&repo, "b").await;
    let mut events = vec![verdict(&"f".repeat(base.len()), &a)];
    assert!(walk(&repo, &b, &events, &[]).await.is_err());
    events.push(verdict(&"e".repeat(base.len()), &b));
    events.push(verdict(&base, &b));
    let result = walk(&repo, &b, &events, &[]).await.unwrap();
    assert_eq!(result.state, CoverageState::Covered);
    assert_eq!(result.links[0].event_id, Some(events[2].event_id));
}

#[tokio::test]
async fn proofs_use_only_connected_verdicts_and_report_the_nearest_first_parent() {
    let (_tmp, repo) = make_test_repo().await;
    let base = git_ok(&repo, &["rev-parse", "main"]).await;
    git_ok(&repo, &["checkout", "-b", "topic"]).await;
    let a = commit(&repo, "a").await;
    let b = commit(&repo, "b").await;
    let c = commit(&repo, "c").await;
    let mut events = vec![verdict(&base, &a), verdict(&b, &c), verdict(&c, &c)];
    let result = walk(&repo, &c, &events, &[]).await.unwrap();
    assert_eq!(result.state, CoverageState::Uncovered);
    assert_eq!(result.covered_head.as_ref(), Some(&a));
    events.push(verdict(&a, &b));
    let result = walk(&repo, &c, &events, &[]).await.unwrap();
    assert_eq!(result.state, CoverageState::Covered);
    let ids: HashSet<_> = result
        .links
        .iter()
        .filter_map(|link| link.event_id)
        .collect();
    assert_eq!(
        ids,
        HashSet::from([events[0].event_id, events[1].event_id, events[3].event_id])
    );
    assert!(walk(&repo, "HEAD", &events, &[]).await.is_err());
    let blob = git_ok(&repo, &["rev-parse", "HEAD:a"]).await;
    assert!(walk(&repo, &blob, &events, &[]).await.is_err());
}

#[tokio::test]
async fn ranged_child_needs_a_covered_fork_and_cannot_certify_an_octopus() {
    let (_tmp, repo) = make_test_repo().await;
    let base = git_ok(&repo, &["rev-parse", "main"]).await;
    git_ok(&repo, &["checkout", "-b", "topic"]).await;
    let fork = commit(&repo, "fork").await;
    git_ok(&repo, &["checkout", "-b", "child"]).await;
    let child = commit(&repo, "child").await;
    git_ok(&repo, &["checkout", "topic"]).await;
    git_ok(&repo, &["merge", "--no-ff", "--no-edit", "child"]).await;
    let merged = git_ok(&repo, &["rev-parse", "HEAD"]).await;
    let heads = [format!("{fork}..{child}")];
    let events = [verdict(&base, &fork)];
    let result = walk(&repo, &merged, &events, &heads).await.unwrap();
    assert_eq!(result.state, CoverageState::Covered);
    assert!(result
        .links
        .iter()
        .any(|link| link.event_id == Some(events[0].event_id)));
    let result = walk(&repo, &merged, &[], &heads).await.unwrap();
    assert_eq!(result.covered_head, Some(base.clone()));
    let parents: [&str; 6] = ["-p", &base, "-p", &fork, "-p", &child];
    let args = [
        &["commit-tree", "HEAD^{tree}", "-m", "octopus"][..],
        &parents,
    ]
    .concat();
    let octopus = git_ok(&repo, &args).await;
    let result = walk(&repo, &octopus, &events, &[fork, child])
        .await
        .unwrap();
    assert_eq!(result.state, CoverageState::Uncovered);
    assert_eq!(result.covered_head, Some(base));
}

#[tokio::test]
async fn upstream_and_a_review_from_an_older_upstream_commit_both_count() {
    let (_tmp, repo) = make_test_repo().await;
    let old = git_ok(&repo, &["rev-parse", "main"]).await;
    commit(&repo, "landed").await;
    assert_eq!(
        walk(&repo, &old, &[], &[]).await.unwrap().state,
        CoverageState::Covered
    );
    git_ok(&repo, &["checkout", "-b", "topic"]).await;
    let head = commit(&repo, "topic").await;
    let result = walk(&repo, &head, &[verdict(&old, &head)], &[])
        .await
        .unwrap();
    assert_eq!(result.state, CoverageState::Covered);
}

use super::{boot_event_wait_engine, router_for, setup_test_db};
use axum::{body::Body, http::Request};
use lucidos_engine::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
};
use lucidos_engine::engine::{
    event_bus::{BusEvent, EventBus, SystemEvent},
    git_ops::{git_cmd, record_hardened, HardenCertificate, HardenTier},
    landing_lane::LaneMember,
    review_verdict::{expected_changed_files, finish_review, ReviewTurn},
    thread_events::{CodingAgent, ReviewRange},
};
use lucidos_engine::test_support::{
    in_engine_child, seed_coding_thread, seed_handoff, seed_pending_change, start_cc_session,
    teardown_test_db,
};
use serde_json::json;
use std::{fs, path::Path};
use tower::ServiceExt;
use uuid::Uuid;

struct Branch {
    repo: tempfile::TempDir,
    name: String,
    owner: Uuid,
    base: String,
}

impl Branch {
    async fn new(bus: &EventBus) -> Self {
        let owner = seed_coding_thread(bus, None).await;
        let mut branch = Self {
            repo: tempfile::tempdir().unwrap(),
            name: format!("claude-code/{owner}"),
            owner,
            base: String::new(),
        };
        branch.git(&["init", "-b", "main"]).await;
        branch.git(&["config", "user.name", "Test"]).await;
        branch
            .git(&["config", "user.email", "test@example.com"])
            .await;
        let lines = (1..=69)
            .map(|i| format!("section {i}\n"))
            .collect::<String>();
        branch.base = branch.commit("guide.md", &lines).await;
        branch.git(&["checkout", "-b", &branch.name]).await;
        branch
    }

    async fn git(&self, args: &[&str]) -> String {
        let out = git_cmd(args, self.repo.path()).await.unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().into()
    }

    async fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"]).await
    }

    async fn commit(&self, path: &str, text: &str) -> String {
        let file = self.repo.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
        self.git(&["add", path]).await;
        self.git(&["commit", "-m", path]).await;
        self.head().await
    }

    async fn review(&self, bus: &EventBus, base: &str, head: &str) {
        self.verdict(bus, self.owner, base, head, "harden", true)
            .await;
    }

    async fn verdict(
        &self,
        bus: &EventBus,
        parent: Uuid,
        base: &str,
        head: &str,
        cycle: &str,
        reviewed: bool,
    ) {
        let child = seed_coding_thread(bus, Some(parent)).await;
        let range = ReviewRange {
            base_sha: base.into(),
            head_sha: head.into(),
            cycle: Some(cycle.into()),
            round: Some(1),
        };
        let turn = ReviewTurn {
            thread_id: child,
            request_event_id: None,
            family: CodingAgent::Pi,
            model: None,
            range: &range,
        };
        let files = expected_changed_files(self.repo.path(), base, head)
            .await
            .unwrap();
        let raw = json!({"status": if reviewed {"reviewed"} else {"unable"}, "summary":"review", "changed_files":files, "findings":[]});
        let report = finish_review(bus, self.repo.path(), turn, &raw.to_string()).await;
        let recorded: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM events WHERE event_type = 'ReviewVerdictRecorded' AND payload->'data'->>'review_thread_id' = $1)")
            .bind(child.to_string()).fetch_one(bus.pool()).await.unwrap();
        assert_eq!(recorded, reviewed, "{report}");
    }

    async fn proxy(&self, bus: &EventBus) -> (String, String) {
        let a = self.commit("lib.rs", "fn work() {}\n").await;
        self.review(bus, &self.base, &a).await;
        let b = self.commit("lib.rs", "pub fn work() {}\n").await;
        self.review(bus, &a, &b).await;
        self.git(&["mv", "guide.md", "manual.md"]).await;
        self.git(&["commit", "-m", "move guide"]).await;
        (b, self.head().await)
    }

    async fn advance_main(&self) -> String {
        self.git(&["checkout", "main"]).await;
        let tip = self.commit("landed.rs", "pub fn landed() {}\n").await;
        self.git(&["checkout", &self.name]).await;
        tip
    }
}

enum Expected<'a> {
    Covered,
    Missing(Option<&'a str>),
    Unknown,
}

struct Checks {
    app: axum::Router,
    pool: sqlx::PgPool,
    failures: Vec<String>,
}

impl Checks {
    async fn mark(&mut self, label: &str, branch: &Branch, expected: Expected<'_>) {
        self.post(
            label,
            branch,
            &branch.head().await,
            HardenTier::Full,
            expected,
        )
        .await;
    }

    async fn post(
        &mut self,
        label: &str,
        branch: &Branch,
        sha: &str,
        tier: HardenTier,
        expected: Expected<'_>,
    ) {
        let repo = branch.repo.path();
        let mut request = json!({"repo_root":repo, "branch_name":branch.name, "head_sha":sha});
        if tier == HardenTier::Fast {
            request["tier"] = json!(tier.as_str());
        }
        let response = self
            .app
            .clone()
            .oneshot(
                Request::post("/api/v1/internal/mark-hardened")
                    .header("content-type", "application/json")
                    .header(
                        HEADER_AGENT_ORIGIN_TOKEN,
                        mint_agent_origin_token(Some(branch.owner), 0, None).unwrap(),
                    )
                    .body(Body::from(request.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
        let marked = HardenCertificate::load(&self.pool, repo, &branch.name)
            .await
            .is_some_and(|c| c.covers(sha, tier));
        let ok = match expected {
            Expected::Covered => status == 200 && marked,
            Expected::Missing(base) => {
                status == 409
                    && !marked
                    && body["reason"] == "review-coverage-missing"
                    && base.is_none_or(|base| {
                        body["error"].as_str().is_some_and(|msg| msg.contains(base))
                    })
            }
            Expected::Unknown => {
                status == 409 && !marked && body["reason"] == "review-coverage-unknown"
            }
        };
        if !ok {
            self.failures
                .push(format!("{label}: HTTP {status}, marked={marked}, {body}"));
        }
    }
}

use Expected::{Covered, Missing, Unknown};

#[tokio::test]
async fn marker_requires_exact_review_coverage() {
    if !in_engine_child("review_coverage::marker_requires_exact_review_coverage").await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (seed, _rx) = EventBus::new(pool.clone());
    let restarted = Branch::new(&seed).await;
    let (b, c) = restarted.proxy(&seed).await;
    restarted.review(&seed, &b, &c).await;
    pool.close().await;

    let (engine, _workspace) = boot_event_wait_engine(&db).await;
    lucidos_landing::LandingServiceImpl::register(&engine);
    init_agent_origin_secret("test-review-coverage".into());
    let bus = &engine.event_bus;
    let mut checks = Checks {
        app: router_for(&engine, engine.pool()).await,
        pool: engine.pool().clone(),
        failures: Vec::new(),
    };
    checks.mark("T12 fresh pool", &restarted, Covered).await;
    let proxy = Branch::new(bus).await;
    let (b, _) = proxy.proxy(bus).await;
    checks.mark("T1 docs move", &proxy, Missing(Some(&b))).await;

    let gap = Branch::new(bus).await;
    let a = gap.commit("lib.rs", "fn a() {}").await;
    gap.review(bus, &gap.base, &a).await;
    let b = gap.commit("b.rs", "fn b() {}").await;
    let c = gap.commit("c.rs", "fn c() {}").await;
    gap.review(bus, &b, &c).await;
    checks.mark("T2 gap", &gap, Missing(Some(&a))).await;

    evidence_cases(bus, &mut checks).await;
    history_cases(bus, &mut checks).await;
    lane_cases(bus, &mut checks).await;
    child_checkout_cases(bus, &mut checks).await;
    drop(engine);
    checks.pool.close().await;
    teardown_test_db(&db).await;
    assert!(
        checks.failures.is_empty(),
        "\n{}",
        checks.failures.join("\n")
    );
}

async fn evidence_cases(bus: &EventBus, checks: &mut Checks) {
    let branch = Branch::new(bus).await;
    let a = branch.commit("lib.rs", "fn a() {}").await;
    let outsider = seed_coding_thread(bus, None).await;
    branch
        .verdict(bus, outsider, &branch.base, &a, "harden", true)
        .await;
    checks
        .mark("T3 unrelated thread", &branch, Missing(None))
        .await;
    branch
        .verdict(bus, branch.owner, &branch.base, &a, "harden", false)
        .await;
    checks.mark("T4 no verdict", &branch, Missing(None)).await;
    bus.emit(BusEvent::System(SystemEvent::DomainEvent {
        event_type: "HardeningPassed".into(),
        payload: json!({
            "summary": "Pass", "branch_name": branch.name, "repo_root": branch.repo.path(),
            "commit_sha": a, "reviewed_head": a, "tier": "full", "suites": {"engine": "pass"}
        }),
        depth: 0,
        transient: false,
        actor: None,
    }))
    .await
    .unwrap();
    checks.mark("T5 domain event", &branch, Missing(None)).await;
    fs::create_dir(branch.repo.path().join(".lucidos")).unwrap();
    fs::write(branch.repo.path().join(".lucidos/harden-review-head"), &a).unwrap();
    checks.mark("T6 local file", &branch, Missing(None)).await;

    let exact = Branch::new(bus).await;
    let head = exact.commit("exact.rs", "fn reviewed() {}").await;
    exact.review(bus, &exact.base, &head).await;
    checks.mark("T1c exact verdict", &exact, Covered).await;

    let unknown = Branch::new(bus).await;
    let c = unknown.commit("c.rs", "fn c() {}").await;
    unknown.review(bus, &unknown.base, &c).await;
    fs::rename(
        unknown.repo.path().join(".git"),
        unknown.repo.path().join("unavailable"),
    )
    .unwrap();
    checks
        .post("T13 Git failure", &unknown, &c, HardenTier::Full, Unknown)
        .await;

    let fast = Branch::new(bus).await;
    let fork = fast.commit("parent.rs", "fn parent() {}").await;
    let head = fast.commit("child.rs", "fn child() {}").await;
    integrate(bus, fast.owner, branch.owner, &fork).await;
    assert_eq!(
        lucidos_engine::engine::integrated::expected_harden_tier(bus.pool(), &fast.name).await,
        HardenTier::Fast
    );
    checks
        .post(
            "T14 fast",
            &fast,
            &head,
            HardenTier::Fast,
            Missing(Some(&fork)),
        )
        .await;
    fast.review(bus, &fork, &head).await;
    checks
        .mark(
            "fork is not full coverage",
            &fast,
            Missing(Some(&fast.base)),
        )
        .await;
    checks
        .post(
            "reviewed child range",
            &fast,
            &head,
            HardenTier::Fast,
            Covered,
        )
        .await;
    let mut url =
        reqwest::Url::parse("https://example.com/api/v1/internal/review-coverage").unwrap();
    url.query_pairs_mut()
        .append_pair("repo_root", &fast.repo.path().to_string_lossy())
        .append_pair("branch_name", &fast.name)
        .append_pair("head_sha", &head);
    let uri = format!("{}?{}", url.path(), url.query().unwrap());
    let response = checks
        .app
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let proof: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    if proof["state"] != "covered" || proof["covered_head"] != head {
        checks
            .failures
            .push(format!("expected fast coverage from the fork: {proof}"));
    }

    let plan = Branch::new(bus).await;
    plan.commit("lib.rs", "fn a() {}").await;
    let c = plan.commit("docs/plans/change.md", "# Change").await;
    plan.verdict(bus, plan.owner, &plan.base, &c, "plan", true)
        .await;
    checks.mark("T15 plan cycle", &plan, Missing(None)).await;
}

async fn history_cases(bus: &EventBus, checks: &mut Checks) {
    let branch = Branch::new(bus).await;
    let a = branch.commit("lib.rs", "fn a() {}").await;
    branch.review(bus, &branch.base, &a).await;
    branch.advance_main().await;
    branch.git(&["merge", "--no-edit", "main"]).await;
    checks.mark("T8 clean merge", &branch, Covered).await;
    branch
        .git(&["revert", "--no-edit", "-m", "1", "HEAD"])
        .await;
    assert_eq!(branch.git(&["diff", "--stat", &a, "HEAD"]).await, "");
    checks
        .mark("T17 revert merge", &branch, Missing(None))
        .await;

    let edited = Branch::new(bus).await;
    let a = edited.commit("lib.rs", "fn a() {}").await;
    edited.review(bus, &edited.base, &a).await;
    edited.advance_main().await;
    edited.git(&["merge", "--no-commit", "main"]).await;
    edited.commit("lib.rs", "fn resolution() {}").await;
    checks.mark("T9 edited merge", &edited, Missing(None)).await;

    let empty = Branch::new(bus).await;
    let a = empty.commit("lib.rs", "fn a() {}").await;
    empty.review(bus, &empty.base, &a).await;
    empty.git(&["commit", "--allow-empty", "-m", "empty"]).await;
    checks.mark("T10 empty commit", &empty, Covered).await;

    let mut moving = Branch::new(bus).await;
    let frozen = moving.commit("lib.rs", "fn a() {}").await;
    let b = moving.commit("b.rs", "fn b() {}").await;
    moving.review(bus, &moving.base, &frozen).await;
    checks
        .mark("T11 frozen head", &moving, Missing(Some(&frozen)))
        .await;
    moving.owner = seed_handoff(bus, moving.owner, None).await;
    start_cc_session(bus, moving.owner, &moving.name, None).await;
    moving.review(bus, &frozen, &b).await;
    checks.mark("T16 successor", &moving, Covered).await;

    let advanced = Branch::new(bus).await;
    let a = advanced.commit("lib.rs", "fn a() {}").await;
    let main = advanced.advance_main().await;
    advanced.review(bus, &main, &a).await;
    checks.mark("T18 triple-dot base", &advanced, Covered).await;

    let other = Branch::new(bus).await;
    let gap = other.commit("unreviewed.txt", "not landed").await;
    other.git(&["branch", "develop", &gap]).await;
    other
        .git(&["update-ref", "refs/remotes/origin/develop", &gap])
        .await;
    other
        .git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/develop",
        ])
        .await;
    let head = other.commit("edit.txt", "reviewed").await;
    other.review(bus, &gap, &head).await;
    checks
        .mark(
            "origin default is not the landing branch",
            &other,
            Missing(Some(&other.base)),
        )
        .await;
    other.git(&["branch", "-D", "main"]).await;
    checks
        .mark("missing main is unknown", &other, Unknown)
        .await;
}

async fn integrate(bus: &EventBus, child: Uuid, parent: Uuid, fork: &str) {
    sqlx::query("UPDATE thread_summaries SET coding_agent_integrated = TRUE, parent_thread_id = $2, coding_agent_fork_sha = $3 WHERE thread_id = $1")
        .bind(child).bind(parent).bind(fork).execute(bus.pool()).await.unwrap();
}

async fn child_checkout_cases(bus: &EventBus, checks: &mut Checks) {
    let parent = Branch::new(bus).await;
    let child = seed_coding_thread(bus, Some(parent.owner)).await;
    let name = format!("claude-code/{child}");
    integrate(bus, child, parent.owner, &parent.base).await;
    parent.git(&["checkout", "-b", &name]).await;
    let head = parent.commit("child.rs", "fn child() {}").await;
    parent.git(&["checkout", &parent.name]).await;
    parent.git(&["merge", "--no-ff", "--no-edit", &name]).await;
    let other = tempfile::tempdir().unwrap();
    record_hardened(bus.pool(), other.path(), &name, &head, HardenTier::Fast)
        .await
        .unwrap();
    checks
        .mark("other checkout's child", &parent, Missing(None))
        .await;
    record_hardened(
        bus.pool(),
        parent.repo.path(),
        &name,
        &head,
        HardenTier::Fast,
    )
    .await
    .unwrap();
    checks.mark("same checkout's child", &parent, Covered).await;
}

async fn lane_cases(bus: &EventBus, checks: &mut Checks) {
    let mut lane = Branch::new(bus).await;
    let batch_id = Uuid::new_v4();
    let member = lane.name.clone();
    let snapshot_sha = lane.commit("member.rs", "fn member() {}").await;
    let change_id = seed_pending_change(bus, lane.owner, &member).await;
    record_hardened(
        bus.pool(),
        Path::new("/tmp"),
        &member,
        &snapshot_sha,
        HardenTier::Full,
    )
    .await
    .unwrap();
    lane.git(&["checkout", "-b", "published", "main"]).await;
    let published = lane.commit("published.txt", "origin first").await;
    lane.git(&["update-ref", "refs/remotes/origin/main", &published])
        .await;
    lane.name = lucidos_engine::core::git::lane_branch(batch_id);
    lane.owner = Uuid::new_v4();
    start_cc_session(bus, lane.owner, &lane.name, None).await;
    lane.git(&["checkout", "-b", &lane.name, &published]).await;
    checks
        .mark("tracking ref alone is not upstream", &lane, Missing(None))
        .await;
    bus.emit(BusEvent::System(SystemEvent::LaneBatchStarted {
        batch_id,
        members: vec![LaneMember {
            change_id,
            snapshot_sha,
            remote: None,
        }],
        base_sha: published.clone(),
        lane_thread_id: lane.owner,
    }))
    .await
    .unwrap();
    checks.mark("origin-first batch base", &lane, Covered).await;
    lane.git(&["merge", "--no-ff", "--no-edit", &member]).await;
    checks.mark("T19 certified member", &lane, Covered).await;
    let child = seed_coding_thread(bus, Some(lane.owner)).await;
    let name = format!("claude-code/{child}");
    lane.git(&["checkout", "-b", &name]).await;
    let fork = lane.commit("gap.rs", "fn gap() {}").await;
    integrate(bus, child, lane.owner, &fork).await;
    let head = lane.commit("child.rs", "fn child() {}").await;
    record_hardened(bus.pool(), lane.repo.path(), &name, &head, HardenTier::Fast)
        .await
        .unwrap();
    let heads = lucidos_engine::engine::integrated::integrated_child_heads(
        bus.pool(),
        lane.repo.path(),
        &lane.name,
    )
    .await
    .unwrap();
    assert_eq!(heads, vec![format!("{fork}..{head}")]);
    lane.git(&["checkout", &lane.name]).await;
    lane.git(&["merge", "--no-ff", "--no-edit", &name]).await;
    checks
        .mark("T19 uncovered fork", &lane, Missing(None))
        .await;
}

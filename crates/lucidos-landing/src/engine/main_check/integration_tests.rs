use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use uuid::Uuid;

use super::driver::{Driver, DriverHooks, DriverSetup, MainCheckMsg, ENGINE_RESTARTED};
use super::fix_thread::{fix_thread_implementer, FixThreadOpening};
use super::runner::{spawn_runner, MainCheckCommand, ReportedVerdict, RunTarget, RunnerSlot};
use super::snapshot::{MainCheckSnapshot, MainCheckState};
use super::{forward_landings, landing_of, CloseRefusal, MainCheckSetting, LANDING_EVENT_TYPES};
use crate::engine::event_bus::{BusEvent, EventBus, LagReplay, ReplayScope};
use crate::engine::git_ops::{git_cmd, LandingOrder};
use crate::engine::thread_events::{
    EngineReason, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use crate::test_support::{
    flood_past_bus_capacity, setup_test_db, start_cc_session, teardown_test_db,
};

const RUN_URL: &str = "https://example.invalid/actions/runs/7";
const RUN_BRANCH: &str = "e2e/20261019-120000-ab12";

fn reporting_script(verdict: &str, summary: &str) -> String {
    reporting_script_with(verdict, summary, "")
}

fn reporting_script_with(verdict: &str, summary: &str, extra: &str) -> String {
    format!(
        "#!/bin/bash\necho \"$1\" >>\"$(dirname \"$0\")/shas\"\n\
         echo \"main-check run {RUN_URL} {RUN_BRANCH}\"\n\
         echo 'main-check verdict {{\"verdict\": \"{verdict}\", \"run_url\": \"{RUN_URL}\", \
         \"summary\": \"{summary}\", \"tail\": \"test result: FAILED\"{extra}}}'\n"
    )
}

const HANGING_SCRIPT: &str =
    "#!/bin/bash\necho $$ >\"$(dirname \"$0\")/pid\"\nwhile :; do sleep 1; done\n";

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    script_dir: PathBuf,
    pool: sqlx::PgPool,
    db: String,
    bus: EventBus,
    opened: Arc<Mutex<Vec<FixThreadOpening>>>,
    published: Arc<Mutex<Vec<MainCheckSnapshot>>>,
    runner: Arc<RunnerSlot>,
    machine_made: bool,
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

async fn fixture(script: &str) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let script_dir = tmp.path().join("check");
    std::fs::create_dir_all(repo.join("scripts/lib")).unwrap();
    std::fs::create_dir_all(&script_dir).unwrap();
    std::fs::write(repo.join("scripts/lib/release_tree.sh"), "# stand-in\n").unwrap();
    git(&repo, &["init", "-b", "main"]).await;
    git(&repo, &["config", "user.email", "test@example.com"]).await;
    git(&repo, &["config", "user.name", "Test"]).await;
    git(&repo, &["add", "."]).await;
    git(&repo, &["commit", "-m", "init"]).await;
    git(
        &repo,
        &[
            "remote",
            "add",
            "lucidos",
            "https://example.invalid/mirror.git",
        ],
    )
    .await;
    write_script(&script_dir, script);
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    Fixture {
        _tmp: tmp,
        repo,
        script_dir,
        pool,
        db,
        bus,
        opened: Arc::default(),
        published: Arc::default(),
        runner: Arc::default(),
        machine_made: false,
    }
}

fn write_script(dir: &Path, body: &str) {
    crate::runtime::stub_executable::write_stub_executable(&dir.join("main-check.sh"), body);
}

impl Fixture {
    fn driver(&self) -> (Driver, UnboundedReceiver<MainCheckMsg>) {
        let (tx, rx) = unbounded_channel();
        let opened = self.opened.clone();
        let published = self.published.clone();
        let setup = DriverSetup {
            pool: self.pool.clone(),
            bus: self.bus.clone(),
            repo_root: self.repo.clone(),
            machine_made: self.machine_made,
            command: MainCheckCommand {
                program: self.script_dir.join("main-check.sh"),
                cwd: self.repo.clone(),
            },
            workspace_name: "myws".into(),
            tx,
            runner: self.runner.clone(),
        };
        let hooks = DriverHooks {
            open_fix_thread: Box::new(move |opening| {
                opened.lock().unwrap().push(opening);
            }),
            publish: Box::new(move |snapshot| published.lock().unwrap().push(snapshot)),
        };
        (Driver::new(setup, hooks), rx)
    }

    async fn land_commit(&self, file: &str) -> (String, String) {
        let pre = git(&self.repo, &["rev-parse", "main"]).await;
        std::fs::write(self.repo.join(file), file).unwrap();
        git(&self.repo, &["add", file]).await;
        git(&self.repo, &["commit", "-m", &format!("land {file}")]).await;
        (pre, git(&self.repo, &["rev-parse", "main"]).await)
    }

    async fn count(&self, event_type: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE event_type = $1")
            .bind(event_type)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn latest(&self, event_type: &str) -> serde_json::Value {
        sqlx::query_scalar(
            "SELECT payload->'data' FROM events WHERE event_type = $1 \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(event_type)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    fn snapshot(&self) -> MainCheckSnapshot {
        self.published
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default()
    }

    fn shas_checked(&self) -> Vec<String> {
        std::fs::read_to_string(self.script_dir.join("shas"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

fn landed(thread: Uuid, pre: &str) -> MainCheckMsg {
    MainCheckMsg::Landed {
        thread_id: Some(thread),
        pre_sha: Some(pre.to_string()),
    }
}

async fn tests_started(fx: &Fixture, driver: &mut Driver) {
    let started = fx.latest("MainCheckStarted").await;
    let check_id: Uuid = serde_json::from_value(started["check_id"].clone()).unwrap();
    driver.handle(MainCheckMsg::TestsStarted { check_id }).await;
}

async fn run_to_end(driver: &mut Driver, rx: &mut UnboundedReceiver<MainCheckMsg>) {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .expect("the check ended in time")
            .expect("the runner reports");
        let ended = matches!(msg, MainCheckMsg::Ended { .. });
        driver.handle(msg).await;
        if ended {
            let (reply, answer) = tokio::sync::oneshot::channel();
            driver
                .handle(MainCheckMsg::FixNow { actor: None, reply })
                .await;
            let _ = answer.await;
            return;
        }
    }
}

#[tokio::test]
async fn a_landing_runs_the_check_on_main_and_a_pass_reads_passed() {
    let fx = fixture(&reporting_script("pass", "Every suite passed.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, main) = fx.land_commit("a.txt").await;

    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    let started = fx.latest("MainCheckStarted").await;
    assert_eq!(started["from_sha"], pre.as_str());
    assert_eq!(started["to_sha"], main.as_str());
    assert_eq!(fx.snapshot().state, MainCheckState::Running);

    run_to_end(&mut driver, &mut rx).await;
    assert_eq!(
        fx.shas_checked(),
        vec![main.clone()],
        "the script checked main"
    );
    assert!(
        fx.published
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.state == MainCheckState::Running && s.run_url.as_deref() == Some(RUN_URL)),
        "the running check linked its run"
    );
    assert_eq!(fx.count("MainCheckPassed").await, 1);
    assert_eq!(fx.latest("MainCheckPassed").await["run_url"], RUN_URL);
    let snapshot = fx.snapshot();
    assert_eq!(snapshot.state, MainCheckState::Passed);
    assert_eq!(snapshot.to_sha.as_deref(), Some(main.as_str()));
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn landings_while_a_check_runs_coalesce_into_the_next_check() {
    let fx = fixture(&reporting_script("pass", "Every suite passed.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, first) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    tests_started(&fx, &mut driver).await;
    let (b_pre, _) = fx.land_commit("b.txt").await;
    driver.handle(landed(Uuid::new_v4(), &b_pre)).await;
    let (c_pre, last) = fx.land_commit("c.txt").await;
    driver.handle(landed(Uuid::new_v4(), &c_pre)).await;
    assert_eq!(fx.count("MainCheckStarted").await, 1, "one check at a time");

    run_to_end(&mut driver, &mut rx).await;
    assert_eq!(fx.count("MainCheckStarted").await, 2);
    let next = fx.latest("MainCheckStarted").await;
    assert_eq!(next["from_sha"], first.as_str());
    assert_eq!(next["to_sha"], last.as_str());
    run_to_end(&mut driver, &mut rx).await;
    assert_eq!(fx.count("MainCheckPassed").await, 2);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_red_carries_its_failed_tests_into_the_event_and_the_prompt() {
    let failures = r#", "failures": [{"suite": "engine", "name": "engine::a::b", "detail": "panicked at a.rs:1"}]"#;
    let fx = fixture(&reporting_script_with("fail", "Failed: engine.", failures)).await;
    let (mut driver, mut rx) = fx.driver();
    let author = Uuid::new_v4();
    start_cc_session(&fx.bus, author, "lucidos-author", None).await;
    let (pre, main) = fx.land_commit("a.txt").await;
    emit_applied(&fx.bus, author, &main, "Fix the parser").await;

    driver.handle(landed(author, &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    let failed = fx.latest("MainCheckFailed").await;
    assert_eq!(failed["failures"][0]["name"], "engine::a::b");
    {
        let opened = fx.opened.lock().unwrap();
        let prompt = &opened[0].prompt;
        assert!(prompt.contains("- engine: engine::a::b\n```\npanicked at a.rs:1\n```"));
        assert!(!prompt.contains("test result: FAILED"), "{prompt}");
    }
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_red_keeps_checking_under_one_repair_until_its_fix_lands() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let author = Uuid::new_v4();
    start_cc_session(&fx.bus, author, "lucidos-author", None).await;
    let (pre, main) = fx.land_commit("a.txt").await;
    emit_applied(&fx.bus, author, &main, "Fix the parser").await;

    driver.handle(landed(author, &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    let failed = fx.latest("MainCheckFailed").await;
    assert_eq!(failed["summary"], "Failed: engine.");
    assert_eq!(failed["tail"], "test result: FAILED");
    let fix_thread: Uuid = serde_json::from_value(failed["fix_thread_id"].clone()).unwrap();
    {
        let opened = fx.opened.lock().unwrap();
        assert_eq!(opened.len(), 1, "exactly one fix thread");
        let FixThreadOpening {
            thread_id: thread,
            prompt,
            title,
            implementer,
            reason,
        } = &opened[0];
        assert_eq!(*implementer, fix_thread_implementer());
        assert_eq!(*reason, EngineReason::MainCheckRed);
        assert_eq!(*thread, fix_thread);
        assert_eq!(title, "Fix main: Failed: engine.");
        for needle in [
            "Failed: engine.",
            RUN_URL,
            "test result: FAILED",
            &format!("{pre}..{main}"),
            &format!("[Fix the parser](thread:myws/{author})"),
        ] {
            assert!(prompt.contains(needle), "missing {needle:?} in:\n{prompt}");
        }
    }
    let snapshot = fx.snapshot();
    assert_eq!(snapshot.state, MainCheckState::Red);
    assert_eq!(snapshot.fix_thread_id, Some(fix_thread));

    let (other_pre, _) = fx.land_commit("b.txt").await;
    driver.handle(landed(Uuid::new_v4(), &other_pre)).await;
    assert_eq!(
        fx.count("MainCheckStarted").await,
        2,
        "red allows new checks"
    );
    assert_eq!(fx.snapshot().state, MainCheckState::Red);

    let (fix_pre, fixed) = fx.land_commit("fix.txt").await;
    driver.handle(landed(fix_thread, &fix_pre)).await;
    let closed = fx.latest("MainCheckRedClosed").await;
    assert_eq!(closed["reason"], "fix_landed");
    assert_eq!(fx.count("MainCheckStarted").await, 2);
    let next = fx.latest("MainCheckStarted").await;
    assert_eq!(next["from_sha"], main.as_str());
    assert_ne!(next["to_sha"], fixed.as_str());
    run_to_end(&mut driver, &mut rx).await;
    assert_eq!(fx.count("MainCheckStarted").await, 3);
    assert_eq!(
        fx.latest("MainCheckStarted").await["to_sha"],
        fixed.as_str()
    );
    assert_eq!(
        fx.opened.lock().unwrap().len(),
        1,
        "superseded failure opens nothing"
    );
    assert!(fx.latest("MainCheckFailed").await["superseded_by_fix"].is_string());
    run_to_end(&mut driver, &mut rx).await;
    assert_eq!(
        fx.opened.lock().unwrap().len(),
        2,
        "the fixed main has its own verdict"
    );
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_late_fix_landing_keeps_the_current_tip_failure_authoritative() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let author = Uuid::new_v4();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(author, &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    let fix_thread = fx.opened.lock().unwrap()[0].thread_id;
    start_cc_session(&fx.bus, fix_thread, "lucidos-fix", None).await;
    let (fix_pre, fixed) = fx.land_commit("fix.txt").await;
    emit_applied(&fx.bus, fix_thread, &fixed, "Fix main").await;
    driver.handle(landed(author, &fix_pre)).await;
    driver.handle(landed(fix_thread, &fix_pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    let failed = fx.latest("MainCheckFailed").await;
    assert!(failed["superseded_by_fix"].is_null());
    assert_eq!(fx.snapshot().state, MainCheckState::Red);
    assert_eq!(fx.opened.lock().unwrap().len(), 2);
    let (mut restored, _rx) = fx.driver();
    restored.handle(MainCheckMsg::Restore).await;
    assert_eq!(fx.snapshot().state, MainCheckState::Red);
    assert_eq!(
        fx.snapshot().fix_thread_id,
        Some(serde_json::from_value(failed["fix_thread_id"].clone()).unwrap())
    );
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn the_maintainer_closes_the_red_and_a_second_close_is_refused() {
    let fx = fixture(&reporting_script("fail", "Failed: api.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    run_to_end(&mut driver, &mut rx).await;

    let actor = MessageOrigin::Device {
        device_id: "test-device".into(),
    };
    assert_eq!(close(&mut driver, Some(actor)).await, Ok(()));
    let closed = fx.latest("MainCheckRedClosed").await;
    assert_eq!(closed["reason"], "closed");
    assert_eq!(closed["actor"]["device_id"], "test-device");
    assert_eq!(fx.snapshot().state, MainCheckState::Idle);
    assert_eq!(close(&mut driver, None).await, Err(CloseRefusal::NoRed));
    assert_eq!(
        fx.count("MainCheckStarted").await,
        1,
        "nothing landed meanwhile"
    );
    teardown_test_db(&fx.db).await;
}

async fn close(driver: &mut Driver, actor: Option<MessageOrigin>) -> Result<(), CloseRefusal> {
    let (reply, answer) = tokio::sync::oneshot::channel();
    driver.handle(MainCheckMsg::Close { actor, reply }).await;
    answer.await.unwrap()
}

#[tokio::test]
async fn no_verdict_is_abandoned_and_starts_nothing_by_itself() {
    let fx = fixture(&reporting_script("no-verdict", "the push was refused")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    tests_started(&fx, &mut driver).await;
    let (b_pre, _) = fx.land_commit("b.txt").await;
    driver.handle(landed(Uuid::new_v4(), &b_pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    assert_eq!(
        fx.latest("MainCheckAbandoned").await["reason"],
        "the push was refused"
    );
    assert_eq!(
        fx.count("MainCheckStarted").await,
        1,
        "an abandoned check starts nothing"
    );
    assert_eq!(fx.snapshot().state, MainCheckState::Idle);

    let (c_pre, last) = fx.land_commit("c.txt").await;
    driver.handle(landed(Uuid::new_v4(), &c_pre)).await;
    let next = fx.latest("MainCheckStarted").await;
    assert_eq!(
        next["from_sha"],
        pre.as_str(),
        "the range still starts at the first unchecked landing"
    );
    assert_eq!(next["to_sha"], last.as_str());
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_script_that_ends_without_a_verdict_is_abandoned() {
    let fx = fixture("#!/bin/bash\necho noise\nexit 3\n").await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    let reason = fx.latest("MainCheckAbandoned").await["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(reason.contains("without a verdict"), "{reason}");
    assert_eq!(fx.count("MainCheckPassed").await, 0);
    teardown_test_db(&fx.db).await;
}

impl Fixture {
    async fn snapshot_adding(&self, file: &str) -> String {
        let branch = format!("lucidos-{}", file.replace('.', "-"));
        let wt = self.script_dir.join(format!("wt-{branch}"));
        let wt_path = wt.to_str().unwrap();
        git(
            &self.repo,
            &["worktree", "add", "-b", &branch, wt_path, "main"],
        )
        .await;
        std::fs::write(wt.join(file), file).unwrap();
        git(&wt, &["add", file]).await;
        git(&wt, &["commit", "-m", &format!("add {file}")]).await;
        let head = git(&wt, &["rev-parse", "HEAD"]).await;
        git(&self.repo, &["worktree", "remove", "--force", wt_path]).await;
        head
    }

    async fn land_through_the_lane(&self, snapshot: &str) -> String {
        use crate::engine::landing_lane::{publish_clean_pass, LandingInput};
        let input = LandingInput {
            change_id: Uuid::new_v4(),
            snapshot_sha: snapshot.to_string(),
            subject: "Land: a change".into(),
            body: "Branch: a branch".into(),
        };
        let published = tokio::time::timeout(
            Duration::from_secs(20),
            publish_clean_pass(
                &[],
                crate::engine::git_ops::MainLocks::private_for_test(),
                &self.repo,
                &LandingOrder::OriginFirst,
                &[input],
            ),
        )
        .await
        .expect("the landing waits on nothing")
        .expect("the landing published")
        .published();
        assert_eq!(published.failed, None);
        assert_ne!(published.main_now(), published.base, "main moved");
        git(&self.repo, &["rev-parse", "main"]).await
    }
}

#[tokio::test]
async fn a_landing_moves_main_while_a_check_runs() {
    let fx = fixture(HANGING_SCRIPT).await;
    let (mut driver, _rx) = fx.driver();
    let (pre, checked) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    let pid = wait_for_pid(&fx.script_dir.join("pid")).await;
    assert_eq!(fx.snapshot().state, MainCheckState::Running);
    tests_started(&fx, &mut driver).await;

    let snapshot = fx.snapshot_adding("b.txt").await;
    let main = fx.land_through_the_lane(&snapshot).await;
    assert!(fx.repo.join("b.txt").exists(), "the landing reached main");
    assert!(process_alive(pid), "the check is still running");
    assert_eq!(fx.snapshot().state, MainCheckState::Running);

    driver.handle(landed(Uuid::new_v4(), &checked)).await;
    assert_eq!(
        fx.count("MainCheckStarted").await,
        1,
        "the landing joins the next check rather than starting a second"
    );
    tokio::time::timeout(Duration::from_secs(15), fx.runner.stop())
        .await
        .expect("the check stops in time");
    assert_ne!(main, checked);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_landing_moves_main_while_github_gives_no_verdict() {
    let script = format!(
        "{}exit 76\n",
        reporting_script("no-verdict", "GitHub is unreachable.")
    );
    let fx = fixture(&script).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    assert_eq!(fx.count("MainCheckStarted").await, 1);

    let during = fx.snapshot_adding("b.txt").await;
    fx.land_through_the_lane(&during).await;
    run_to_end(&mut driver, &mut rx).await;
    assert_eq!(
        fx.latest("MainCheckAbandoned").await["reason"],
        "GitHub is unreachable."
    );
    assert_eq!(fx.snapshot().state, MainCheckState::Idle);

    let after = fx.snapshot_adding("c.txt").await;
    let before_after = git(&fx.repo, &["rev-parse", "main"]).await;
    let main = fx.land_through_the_lane(&after).await;
    assert!(fx.repo.join("b.txt").exists() && fx.repo.join("c.txt").exists());
    driver.handle(landed(Uuid::new_v4(), &before_after)).await;
    let next = fx.latest("MainCheckStarted").await;
    assert_eq!(
        next["from_sha"],
        pre.as_str(),
        "the next check still starts at the first unchecked landing"
    );
    assert_eq!(next["to_sha"], main.as_str());
    tokio::time::timeout(Duration::from_secs(15), fx.runner.stop())
        .await
        .expect("the check stops in time");
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_checkout_that_cannot_run_the_check_stays_idle_and_says_why() {
    let fx = fixture(&reporting_script("pass", "ok")).await;
    git(&fx.repo, &["remote", "remove", "lucidos"]).await;
    let (mut driver, _rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    assert_eq!(fx.count("MainCheckStarted").await, 0);
    let snapshot = fx.snapshot();
    assert_eq!(snapshot.state, MainCheckState::Unavailable);
    assert!(snapshot.summary.unwrap().contains("'lucidos' remote"));
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn only_the_here_setting_starts_a_check_and_switching_to_it_checks_what_landed() {
    let fx = fixture(&reporting_script("pass", "ok")).await;
    let (mut driver, mut rx) = fx.driver();
    set_main_check(&fx, "another-host").await;
    let (pre, main) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    assert_eq!(fx.count("MainCheckStarted").await, 0);
    let snapshot = fx.snapshot();
    assert_eq!(snapshot.setting, Some(MainCheckSetting::AnotherHost));
    assert_eq!(snapshot.state, MainCheckState::Unavailable);
    assert!(snapshot.summary.unwrap().contains("another host"));

    set_main_check(&fx, "here").await;
    driver.handle(MainCheckMsg::SettingChanged).await;
    let started = fx.latest("MainCheckStarted").await;
    assert_eq!(started["from_sha"], pre.as_str());
    assert_eq!(started["to_sha"], main.as_str());
    assert_eq!(fx.snapshot().setting, Some(MainCheckSetting::Here));
    run_to_end(&mut driver, &mut rx).await;
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_machine_made_workspace_never_starts_a_check_even_when_set_to_here() {
    let mut fx = fixture(&reporting_script("pass", "ok")).await;
    fx.machine_made = true;
    let (mut driver, _rx) = fx.driver();
    set_main_check(&fx, "here").await;
    driver.handle(MainCheckMsg::SettingChanged).await;
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    assert_eq!(fx.count("MainCheckStarted").await, 0);
    assert_eq!(fx.snapshot().setting, Some(MainCheckSetting::AnotherHost));
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn the_unset_setting_follows_whether_this_checkout_can_run_the_check() {
    let fx = fixture(&reporting_script("pass", "ok")).await;
    let (mut driver, _rx) = fx.driver();
    driver.handle(MainCheckMsg::SettingChanged).await;
    assert_eq!(fx.snapshot().setting, Some(MainCheckSetting::Here));
    git(&fx.repo, &["remote", "remove", "lucidos"]).await;
    driver.handle(MainCheckMsg::SettingChanged).await;
    assert_eq!(fx.snapshot().setting, Some(MainCheckSetting::Off));
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_followed_main_starts_a_check_and_a_restart_owes_it() {
    let fx = fixture(&reporting_script("pass", "ok")).await;
    let (pre, main) = fx.land_commit("a.txt").await;
    let followed = BusEvent::System(crate::engine::event_bus::SystemEvent::MainFollowed {
        repo: fx.repo.display().to_string(),
        from_sha: pre.clone(),
        to_sha: main.clone(),
    });
    let msg = landing_of(&followed).expect("a followed main is a landing");
    let (mut driver, mut rx) = fx.driver();
    driver.handle(msg).await;
    let started = fx.latest("MainCheckStarted").await;
    assert_eq!(started["from_sha"], pre.as_str());
    assert_eq!(started["to_sha"], main.as_str());
    run_to_end(&mut driver, &mut rx).await;

    fx.bus.emit(followed).await.unwrap();
    let records = super::driver::load_records(&fx.pool).await.unwrap();
    assert!(records.iter().any(|record| matches!(
        record,
        super::recovery::MainCheckRecord::Landed { thread_id: None, pre_sha: Some(sha) } if *sha == pre
    )));
    teardown_test_db(&fx.db).await;
}

const BUILDING_SCRIPT: &str = "#!/bin/bash\ndir=\"$(dirname \"$0\")\"\n\
     echo \"$1\" >>\"$dir/shas\"\n\
     trap 'echo cancelled >\"$dir/stopped\"; exit 0' TERM\n\
     trap 'echo detached >\"$dir/stopped\"; exit 0' USR2\n\
     echo \"main-check run https://example.invalid/actions/runs/7 e2e/20261019-120000-ab12\"\n\
     if [ $(( $(wc -l <\"$dir/shas\") )) -gt 1 ]; then\n\
       echo 'main-check verdict {\"verdict\": \"pass\", \"summary\": \"ok\"}'\n\
       exit 0\n\
     fi\n\
     if [ -e \"$dir/tests\" ]; then echo 'main-check tests-started'; fi\n\
     while :; do sleep 0.1; done\n";

async fn handle_until(
    driver: &mut Driver,
    rx: &mut UnboundedReceiver<MainCheckMsg>,
    wanted: fn(&MainCheckMsg) -> bool,
) {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .expect("the runner reported in time")
            .expect("the runner reports");
        let done = wanted(&msg);
        driver.handle(msg).await;
        if done {
            return;
        }
    }
}

#[tokio::test]
async fn a_newer_main_cancels_a_building_check_and_checks_the_newest_main() {
    let fx = fixture(BUILDING_SCRIPT).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    handle_until(&mut driver, &mut rx, |m| {
        matches!(m, MainCheckMsg::RunLinked { .. })
    })
    .await;

    let (b_pre, newest) = fx.land_commit("b.txt").await;
    driver.handle(landed(Uuid::new_v4(), &b_pre)).await;
    assert_eq!(
        std::fs::read_to_string(fx.script_dir.join("stopped"))
            .unwrap()
            .trim(),
        "cancelled",
        "the building run was cancelled, not left going"
    );
    let superseded = fx.latest("MainCheckSuperseded").await;
    assert_eq!(superseded["to_sha"], newest.as_str());
    assert_eq!(superseded["run_url"], RUN_URL);
    for verdict in ["MainCheckPassed", "MainCheckFailed", "MainCheckAbandoned"] {
        assert_eq!(
            fx.count(verdict).await,
            0,
            "no {verdict} for a superseded check"
        );
    }
    let next = fx.latest("MainCheckStarted").await;
    assert_eq!(next["from_sha"], pre.as_str());
    assert_eq!(next["to_sha"], newest.as_str());
    run_to_end(&mut driver, &mut rx).await;
    assert_eq!(fx.snapshot().state, MainCheckState::Passed);

    let (mut restarted, _rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    assert_eq!(fx.snapshot().state, MainCheckState::Passed);
    assert_eq!(fx.snapshot().to_sha.as_deref(), Some(newest.as_str()));
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_newer_main_leaves_a_check_whose_tests_started() {
    let fx = fixture(BUILDING_SCRIPT).await;
    std::fs::write(fx.script_dir.join("tests"), "").unwrap();
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    handle_until(&mut driver, &mut rx, |m| {
        matches!(m, MainCheckMsg::TestsStarted { .. })
    })
    .await;

    let (b_pre, _) = fx.land_commit("b.txt").await;
    driver.handle(landed(Uuid::new_v4(), &b_pre)).await;
    assert_eq!(fx.count("MainCheckSuperseded").await, 0);
    assert_eq!(fx.count("MainCheckStarted").await, 1);
    assert!(!fx.script_dir.join("stopped").exists());
    fx.runner.stop().await;
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn every_later_finding_and_the_closing_pass_reach_the_repair_wait() {
    use crate::core::event_subscription::{matchable_payload, EventSubscription};
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    let owner = fx.opened.lock().unwrap()[0].thread_id;
    let prompt = fx.opened.lock().unwrap()[0].prompt.clone();
    let condition = format!("--condition '{{\"fix_thread_id\": \"{owner}\"}}'");
    for needle in [
        "lucidos await-event --on MainCheckFailed --on MainCheckPassed --on MainCheckRedClosed",
        condition.as_str(),
        "lucidos event-waits cancel --all",
    ] {
        assert!(prompt.contains(needle), "missing {needle:?} in:\n{prompt}");
    }

    let (b_pre, _) = fx.land_commit("b.txt").await;
    driver.handle(landed(Uuid::new_v4(), &b_pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    write_script(
        &fx.script_dir,
        &reporting_script_with("pass", "ok", FLAKY_TESTS),
    );
    let (c_pre, _) = fx.land_commit("c.txt").await;
    driver.handle(landed(Uuid::new_v4(), &c_pre)).await;
    run_to_end(&mut driver, &mut rx).await;

    let rows: Vec<(String, serde_json::Value, Option<Uuid>)> = sqlx::query_as(
        "SELECT event_type, payload, thread_id FROM events \
         WHERE event_type IN ('MainCheckFailed', 'MainCheckPassed', 'MainCheckRedClosed') \
         ORDER BY sequence",
    )
    .fetch_all(&fx.pool)
    .await
    .unwrap();
    let delivered: Vec<&str> = rows
        .iter()
        .filter(|(event_type, payload, thread_id)| {
            let payload = matchable_payload(event_type, payload.clone(), *thread_id);
            EventSubscription {
                event_type: event_type.clone(),
                condition: Some(serde_json::json!({"fix_thread_id": owner.to_string()})),
            }
            .matches(event_type, &payload)
        })
        .map(|(event_type, _, _)| event_type.as_str())
        .collect();
    assert_eq!(
        delivered,
        vec![
            "MainCheckFailed",
            "MainCheckFailed",
            "MainCheckPassed",
            "MainCheckRedClosed"
        ]
    );
    teardown_test_db(&fx.db).await;
}

async fn set_main_check(fx: &Fixture, value: &str) {
    crate::core::PreferenceStore::set_row_for_test(
        &fx.pool,
        crate::core::prefs::MAIN_CHECK.key(),
        value,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_restart_before_the_run_is_linked_stops_the_child_and_abandons_the_check() {
    let fx = fixture(HANGING_SCRIPT).await;
    let (mut driver, _rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    let pid = wait_for_pid(&fx.script_dir.join("pid")).await;

    tokio::time::timeout(Duration::from_secs(15), fx.runner.stop())
        .await
        .expect("shutdown stops the child in time");
    assert!(!process_alive(pid), "the child is gone after shutdown");

    let (mut restarted, _rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    assert_eq!(fx.count("MainCheckAbandoned").await, 1);
    assert_eq!(
        fx.latest("MainCheckAbandoned").await["reason"],
        ENGINE_RESTARTED
    );
    assert_eq!(
        fx.count("MainCheckStarted").await,
        1,
        "recovery starts nothing"
    );
    assert_eq!(fx.snapshot().state, MainCheckState::Idle);
    teardown_test_db(&fx.db).await;
}

const LINKING_SCRIPT: &str = "#!/bin/bash\ndir=\"$(dirname \"$0\")\"\n\
     echo \"$*\" >>\"$dir/args\"\n\
     if [ \"${2:-}\" = --attach ]; then\n\
       echo \"main-check run $3 $4\"\n\
       echo 'main-check verdict {\"verdict\": \"pass\", \"summary\": \"ok\"}'\n\
       exit 0\n\
     fi\n\
     trap 'echo detached >\"$dir/stopped\"; exit 0' USR2\n\
     trap 'echo cancelled >\"$dir/stopped\"; exit 0' TERM\n\
     echo \"main-check run https://example.invalid/actions/runs/7 e2e/20261019-120000-ab12\"\n\
     while :; do sleep 0.1; done\n";

#[tokio::test]
async fn a_restart_after_the_run_is_linked_reattaches_to_the_same_run() {
    let fx = fixture(LINKING_SCRIPT).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, main) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    let msg = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .expect("the run line came in time")
        .expect("the runner reports");
    assert!(matches!(msg, MainCheckMsg::RunLinked { .. }));
    driver.handle(msg).await;
    let linked = fx.latest("MainCheckRunLinked").await;
    assert_eq!(linked["run_url"], RUN_URL);
    assert_eq!(linked["branch"], RUN_BRANCH);
    assert_eq!(fx.snapshot().run_url.as_deref(), Some(RUN_URL));

    tokio::time::timeout(Duration::from_secs(15), fx.runner.stop())
        .await
        .expect("shutdown stops the child in time");
    let stopped = std::fs::read_to_string(fx.script_dir.join("stopped")).unwrap();
    assert_eq!(stopped.trim(), "detached", "a linked run is left going");

    let (mut restarted, mut rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    assert_eq!(fx.snapshot().state, MainCheckState::Running);
    run_to_end(&mut restarted, &mut rx).await;
    assert_eq!(fx.count("MainCheckAbandoned").await, 0);
    assert_eq!(fx.count("MainCheckPassed").await, 1);
    assert_eq!(
        fx.count("MainCheckStarted").await,
        1,
        "no second run starts"
    );
    assert_eq!(
        fx.count("MainCheckRunLinked").await,
        1,
        "the same run, once"
    );
    let args = std::fs::read_to_string(fx.script_dir.join("args")).unwrap();
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        vec![
            main.clone(),
            format!("{main} --attach {RUN_URL} {RUN_BRANCH}")
        ]
    );
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_linked_check_that_cannot_reattach_is_abandoned_with_its_run() {
    let fx = fixture(LINKING_SCRIPT).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    let msg = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .expect("the run line came in time")
        .expect("the runner reports");
    driver.handle(msg).await;
    tokio::time::timeout(Duration::from_secs(15), fx.runner.stop())
        .await
        .expect("shutdown stops the child in time");

    git(&fx.repo, &["remote", "remove", "lucidos"]).await;
    let (mut restarted, _rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    assert_eq!(fx.count("MainCheckAbandoned").await, 1);
    assert_eq!(fx.latest("MainCheckAbandoned").await["run_url"], RUN_URL);
    assert_eq!(fx.snapshot().state, MainCheckState::Unavailable);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_stopped_child_finishes_its_cleanup_before_shutdown_returns() {
    let tmp = tempfile::tempdir().unwrap();
    write_script(
        tmp.path(),
        "#!/bin/bash\ndir=\"$(dirname \"$0\")\"\n\
         trap 'sleep 1; echo done >\"$dir/cleaned\"; exit 0' TERM\n\
         echo $$ >\"$dir/pid\"\nwhile :; do sleep 0.1; done\n",
    );
    let slot = Arc::new(RunnerSlot::with_grace(Duration::from_secs(8)));
    let (tx, _rx) = unbounded_channel();
    spawn_runner(
        &script_command(tmp.path()),
        Uuid::new_v4(),
        RunTarget::Commit("sha"),
        tx,
        &slot,
    );
    let pid = wait_for_pid(&tmp.path().join("pid")).await;

    let started = std::time::Instant::now();
    slot.stop().await;
    assert!(
        tmp.path().join("cleaned").exists(),
        "the cleanup ran to its end"
    );
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "the stop returned when the script exited, not at the end of its grace"
    );
    assert!(!process_alive(pid));
}

#[tokio::test]
async fn a_child_that_ignores_the_stop_is_killed_after_its_grace() {
    let tmp = tempfile::tempdir().unwrap();
    write_script(
        tmp.path(),
        "#!/bin/bash\ntrap '' TERM\necho $$ >\"$(dirname \"$0\")/pid\"\n\
         while :; do sleep 0.1; done\n",
    );
    let slot = Arc::new(RunnerSlot::with_grace(Duration::from_millis(500)));
    let (tx, _rx) = unbounded_channel();
    spawn_runner(
        &script_command(tmp.path()),
        Uuid::new_v4(),
        RunTarget::Commit("sha"),
        tx,
        &slot,
    );
    let pid = wait_for_pid(&tmp.path().join("pid")).await;

    tokio::time::timeout(Duration::from_secs(5), slot.stop())
        .await
        .expect("the stop is bounded by its grace");
    assert!(!process_alive(pid), "the child is gone after its grace");
}

#[tokio::test]
async fn a_second_child_never_starts_beside_a_running_one() {
    let tmp = tempfile::tempdir().unwrap();
    write_script(tmp.path(), HANGING_SCRIPT);
    let slot = Arc::new(RunnerSlot::with_grace(Duration::from_secs(2)));
    let (tx, mut rx) = unbounded_channel();
    spawn_runner(
        &script_command(tmp.path()),
        Uuid::new_v4(),
        RunTarget::Commit("a"),
        tx.clone(),
        &slot,
    );
    let pid = wait_for_pid(&tmp.path().join("pid")).await;

    let second = Uuid::new_v4();
    spawn_runner(
        &script_command(tmp.path()),
        second,
        RunTarget::Commit("b"),
        tx,
        &slot,
    );
    match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
        Ok(Some(MainCheckMsg::Ended { check_id, report })) => {
            assert_eq!(check_id, second);
            assert_eq!(report.verdict, ReportedVerdict::NoVerdict);
        }
        _ => panic!("the second start ends at once with no verdict"),
    }
    assert!(process_alive(pid), "the running child is untouched");
    slot.stop().await;
    assert!(!process_alive(pid));
}

fn script_command(dir: &Path) -> MainCheckCommand {
    MainCheckCommand {
        program: dir.join("main-check.sh"),
        cwd: dir.to_path_buf(),
    }
}

async fn wait_for_pid(file: &Path) -> i32 {
    for _ in 0..100 {
        if let Some(pid) = std::fs::read_to_string(file)
            .ok()
            .and_then(|s| s.trim().parse().ok())
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the check script never started");
}

fn process_alive(pid: i32) -> bool {
    crate::engine::ports::landing::process_alive(pid)
}

#[tokio::test]
async fn a_red_survives_a_restart_and_its_prompted_repair_is_not_reopened() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    let owner = fx.snapshot().fix_thread_id.unwrap();
    assert_eq!(fx.opened.lock().unwrap().len(), 1);
    start_cc_session(&fx.bus, owner, "lucidos-fix", None).await;
    let (mut restarted, _rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    assert!(!restarted.repair_waits());
    assert_eq!(fx.snapshot().fix_thread_id, Some(owner));
    assert_eq!(fx.opened.lock().unwrap().len(), 1);
    assert_eq!(fx.count("MainCheckRepairStarted").await, 1);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_deleted_fix_thread_stays_deleted_across_a_restart() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    let fix_thread = fx.opened.lock().unwrap()[0].thread_id;
    fx.bus
        .emit(BusEvent::System(
            crate::engine::event_bus::SystemEvent::ThreadsDeleted {
                thread_ids: vec![fix_thread],
                event_count: 0,
                memory_count: 0,
                worktrees_removed: 0,
                widgets_removed: 0,
                actor: None,
            },
        ))
        .await
        .expect("delete");

    let (mut restarted, _rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    assert_eq!(
        fx.opened.lock().unwrap().len(),
        1,
        "a deleted fix thread never comes back"
    );
    assert_eq!(fx.snapshot().state, MainCheckState::Red);
    assert_eq!(close(&mut restarted, None).await, Ok(()));
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_landing_before_the_restore_waits_for_it() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    assert_eq!(fx.count("MainCheckStarted").await, 1);

    let (mut restarted, _rx) = fx.driver();
    let (b_pre, _) = fx.land_commit("b.txt").await;
    restarted.deliver(landed(Uuid::new_v4(), &b_pre)).await;
    assert_eq!(
        fx.count("MainCheckStarted").await,
        1,
        "nothing is handled before the restore"
    );
    restarted.deliver(MainCheckMsg::Restore).await;
    assert_eq!(
        fx.count("MainCheckStarted").await,
        2,
        "the landing runs only after restore, even while red"
    );
    let snapshot = fx.snapshot();
    assert_eq!(snapshot.state, MainCheckState::Red);
    assert_eq!(close(&mut restarted, None).await, Ok(()));
    assert_eq!(
        fx.count("MainCheckStarted").await,
        2,
        "Close does not duplicate the check already running"
    );
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_fix_that_landed_before_a_restart_closes_the_red_on_recovery() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    let fix_thread = fx.opened.lock().unwrap()[0].thread_id;
    start_cc_session(&fx.bus, fix_thread, "lucidos-fix", None).await;
    let (_, fixed) = fx.land_commit("fix.txt").await;
    emit_applied(&fx.bus, fix_thread, &fixed, "Fix main").await;

    let (mut restarted, _rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    assert_eq!(
        fx.latest("MainCheckRedClosed").await["reason"],
        "fix_landed"
    );
    assert_eq!(fx.snapshot().state, MainCheckState::Idle);
    teardown_test_db(&fx.db).await;
}

#[test]
fn only_a_landing_merge_reads_as_a_landing() {
    let thread = Uuid::new_v4();
    let applied = |landing: Option<&str>| BusEvent::Thread {
        thread_id: thread,
        event: applied_event(Uuid::new_v4(), landing, None),
        meta: EventMeta::NONE,
    };
    match landing_of(&applied(Some("m1"))) {
        Some(MainCheckMsg::Landed { thread_id, pre_sha }) => {
            assert_eq!(thread_id, Some(thread));
            assert_eq!(pre_sha.as_deref(), Some("pre"));
        }
        _ => panic!("a landing merge is a landing"),
    }
    assert!(landing_of(&applied(None)).is_none());
    assert!(landing_of(&BusEvent::System(
        crate::engine::event_bus::SystemEvent::TreeBackfillReset {}
    ))
    .is_none());
}

#[test]
fn the_landing_feed_replays_the_event_a_landing_comes_from() {
    let landing = applied_event(Uuid::new_v4(), Some("m1"), None);
    assert!(LANDING_EVENT_TYPES.contains(&landing.event_type()));
}

#[tokio::test]
async fn a_landing_reaches_the_main_check_through_a_lag() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fix_thread = Uuid::new_v4();
    start_cc_session(&bus, fix_thread, "lucidos-fix", None).await;
    let (mut rx, mut replay) = LagReplay::subscribe(
        &bus,
        ReplayScope::Workspace,
        Some(LANDING_EVENT_TYPES.to_vec()),
    );
    emit_applied(&bus, fix_thread, "m1", "Fix main").await;
    flood_past_bus_capacity(&bus);

    let landings = Mutex::new(Vec::new());
    assert!(
        forward_landings(rx.recv().await, &mut replay, &pool, |msg| {
            if let MainCheckMsg::Landed { thread_id, pre_sha } = msg {
                landings.lock().unwrap().push((thread_id, pre_sha));
            }
        })
        .await
    );
    assert_eq!(
        landings.into_inner().unwrap(),
        vec![(Some(fix_thread), Some("pre".to_string()))]
    );
    teardown_test_db(&db).await;
}

impl Fixture {
    fn hide_main(&self) {
        let git_dir = self.repo.join(".git");
        std::fs::rename(git_dir.join("refs/heads/main"), git_dir.join("main-hidden")).unwrap();
    }

    fn unhide_main(&self) {
        let git_dir = self.repo.join(".git");
        std::fs::rename(git_dir.join("main-hidden"), git_dir.join("refs/heads/main")).unwrap();
    }

    async fn hide_events(&self) {
        sqlx::query("ALTER TABLE events RENAME TO events_hidden")
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn unhide_events(&self) {
        sqlx::query("ALTER TABLE events_hidden RENAME TO events")
            .execute(&self.pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_pass_while_git_cannot_read_main_still_checks_what_landed_during_it() {
    let fx = fixture(&reporting_script("pass", "Every suite passed.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, checked) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    tests_started(&fx, &mut driver).await;
    let (b_pre, last) = fx.land_commit("b.txt").await;
    driver.handle(landed(Uuid::new_v4(), &b_pre)).await;

    fx.hide_main();
    run_to_end(&mut driver, &mut rx).await;
    fx.unhide_main();
    assert_eq!(
        fx.count("MainCheckStarted").await,
        2,
        "the landing during the run gets its check"
    );
    let next = fx.latest("MainCheckStarted").await;
    assert_eq!(next["from_sha"], checked.as_str());
    assert_eq!(next["to_sha"], last.as_str());
    run_to_end(&mut driver, &mut rx).await;
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_fix_landing_while_git_cannot_read_main_still_closes_the_red() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, red_to) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    let fix_thread = fx.opened.lock().unwrap()[0].thread_id;

    let (fix_pre, _) = fx.land_commit("fix.txt").await;
    fx.hide_main();
    driver.handle(landed(fix_thread, &fix_pre)).await;
    fx.unhide_main();
    assert_eq!(
        fx.latest("MainCheckRedClosed").await["reason"],
        "fix_landed"
    );
    assert_eq!(fx.count("MainCheckStarted").await, 1);
    assert_eq!(fx.snapshot().state, MainCheckState::Idle);

    let (next_pre, last) = fx.land_commit("b.txt").await;
    driver.handle(landed(Uuid::new_v4(), &next_pre)).await;
    let next = fx.latest("MainCheckStarted").await;
    assert_eq!(
        next["from_sha"],
        red_to.as_str(),
        "the check covers the fix"
    );
    assert_eq!(next["to_sha"], last.as_str());
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_failed_restore_holds_landings_until_a_retry_restores_the_red() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    let (b_pre, _) = fx.land_commit("b.txt").await;
    let (c_pre, last) = fx.land_commit("c.txt").await;

    let (mut restarted, _rx) = fx.driver();
    fx.hide_events().await;
    let (early_reply, early_answer) = tokio::sync::oneshot::channel();
    restarted
        .deliver(MainCheckMsg::Close {
            actor: None,
            reply: early_reply,
        })
        .await;
    restarted.deliver(MainCheckMsg::Restore).await;
    assert_eq!(
        early_answer.await.unwrap(),
        Err(CloseRefusal::StateUnread),
        "a Close held for the first restore answers when that restore fails"
    );
    restarted.deliver(landed(Uuid::new_v4(), &b_pre)).await;
    let (reply, answer) = tokio::sync::oneshot::channel();
    restarted
        .deliver(MainCheckMsg::Close { actor: None, reply })
        .await;
    assert_eq!(
        answer.await.unwrap(),
        Err(CloseRefusal::StateUnread),
        "a Close answers at once rather than wait for the next landing"
    );
    fx.unhide_events().await;
    restarted.deliver(landed(Uuid::new_v4(), &c_pre)).await;
    assert_eq!(
        fx.count("MainCheckStarted").await,
        2,
        "the retried restore found the red and coalesced the held landings"
    );
    assert_eq!(fx.snapshot().state, MainCheckState::Red);
    assert_eq!(close(&mut restarted, None).await, Ok(()));
    assert_eq!(fx.count("MainCheckStarted").await, 2);
    assert_eq!(fx.latest("MainCheckStarted").await["to_sha"], last.as_str());
    teardown_test_db(&fx.db).await;
}

fn applied_event(change_id: Uuid, landing: Option<&str>, title: Option<&str>) -> ThreadEvent {
    ThreadEvent::ChangeApplied {
        content: Default::default(),
        change_id: change_id.to_string(),
        requires_restart: false,
        client_update: false,
        commits: vec![],
        thread_title: title.map(str::to_string),
        actor: None,
        pre_merge_sha: landing.map(|_| "pre".to_string()),
        post_merge_sha: landing.map(str::to_string),
        landing_merge_sha: landing.map(str::to_string),
        path: String::new(),
    }
}

async fn emit_applied(bus: &EventBus, thread: Uuid, landing: &str, title: &str) {
    let change_id = Uuid::new_v4();
    let meta = || EventMeta {
        channel: Some(EventChannel::CodingAgent),
        ..EventMeta::NONE
    };
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: change_id.to_string(),
            description: Some("work".into()),
            files: vec!["a.rs".into()],
            requires_restart: false,
            origin: None,
            commit_sha: None,
            branch_name: format!("lucidos-{thread}"),
            repo_root: "/repo".into(),
            hardened: true,
            incomplete: false,
            set_aside: false,
            path: String::new(),
            diff: String::new(),
        },
        meta: meta(),
    })
    .await
    .expect("propose");
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: applied_event(change_id, Some(landing), Some(title)),
        meta: meta(),
    })
    .await
    .expect("apply");
}

const FLAKY_TESTS: &str =
    r#", "flaky": [{"suite": "engine", "name": "engine::a::b", "detail": "panicked at a.rs:1"}]"#;

async fn land_and_check(
    fx: &Fixture,
    driver: &mut Driver,
    rx: &mut UnboundedReceiver<MainCheckMsg>,
    thread: Uuid,
    file: &str,
) {
    let (pre, _) = fx.land_commit(file).await;
    driver.handle(landed(thread, &pre)).await;
    run_to_end(driver, rx).await;
}

async fn flaky_fixture() -> Fixture {
    fixture(&reporting_script_with(
        "pass",
        "Every suite passed.",
        FLAKY_TESTS,
    ))
    .await
}

#[tokio::test]
async fn a_pass_with_flaky_tests_opens_one_flaky_fix_thread_and_blocks_nothing() {
    let fx = flaky_fixture().await;
    let (mut driver, mut rx) = fx.driver();
    land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "a.txt").await;

    let passed = fx.latest("MainCheckPassed").await;
    assert_eq!(passed["flaky"][0]["name"], "engine::a::b");
    let flaky_thread: Uuid = serde_json::from_value(passed["flaky_fix_thread_id"].clone()).unwrap();
    {
        let opened = fx.opened.lock().unwrap();
        assert_eq!(opened.len(), 1, "one flaky fix thread");
        assert_eq!(opened[0].thread_id, flaky_thread);
        assert_eq!(opened[0].reason, EngineReason::MainCheckFlaky);
        assert_eq!(opened[0].implementer, fix_thread_implementer());
        assert!(opened[0].title.starts_with("Fix flaky: engine::a::b"));
        for needle in [
            "passed on main",
            "flaky",
            "engine: engine::a::b",
            "panicked at a.rs:1",
        ] {
            assert!(
                opened[0].prompt.contains(needle),
                "missing {needle:?} in:\n{}",
                opened[0].prompt
            );
        }
    }
    let snapshot = fx.snapshot();
    assert_eq!(snapshot.state, MainCheckState::Passed);
    assert_eq!(snapshot.flaky_fix_thread_id, Some(flaky_thread));

    land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "b.txt").await;
    assert_eq!(
        fx.count("MainCheckStarted").await,
        2,
        "a flaky pass holds no check"
    );
    let again = fx.latest("MainCheckPassed").await;
    assert_eq!(again["flaky"][0]["name"], "engine::a::b");
    assert_eq!(
        again["flaky_fix_thread_id"],
        flaky_thread.to_string(),
        "the existing repair owns these findings"
    );
    assert_eq!(fx.opened.lock().unwrap().len(), 1);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_landing_from_the_flaky_thread_closes_it() {
    let fx = flaky_fixture().await;
    let (mut driver, mut rx) = fx.driver();
    land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "a.txt").await;
    let flaky_thread = fx.opened.lock().unwrap()[0].thread_id;

    land_and_check(&fx, &mut driver, &mut rx, flaky_thread, "b.txt").await;
    assert_eq!(
        fx.opened.lock().unwrap().len(),
        2,
        "the pass after it opens a new one"
    );
    assert_ne!(fx.opened.lock().unwrap()[1].thread_id, flaky_thread);
    assert_eq!(
        fx.snapshot().flaky_fix_thread_id,
        Some(fx.opened.lock().unwrap()[1].thread_id)
    );
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_restart_restarts_an_unprompted_flaky_repair_under_its_owner() {
    let fx = flaky_fixture().await;
    let (mut driver, mut rx) = fx.driver();
    land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "a.txt").await;
    let owner = fx.opened.lock().unwrap()[0].thread_id;
    let (mut restarted, _rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    assert!(!restarted.repair_waits());
    {
        let opened = fx.opened.lock().unwrap();
        assert_eq!(opened.len(), 2, "the prompt never reached the thread");
        assert_eq!(opened[1].thread_id, owner);
    }
    assert_eq!(fx.snapshot().flaky_fix_thread_id, Some(owner));
    start_cc_session(&fx.bus, owner, "lucidos-flaky", None).await;
    let (mut prompted, _rx) = fx.driver();
    prompted.handle(MainCheckMsg::Restore).await;
    assert!(!prompted.repair_waits());
    assert_eq!(fx.opened.lock().unwrap().len(), 2);
    teardown_test_db(&fx.db).await;
}

async fn hand_off(fx: &Fixture, old: Uuid) -> Uuid {
    let successor = Uuid::new_v4();
    start_cc_session(&fx.bus, old, "lucidos-old", None).await;
    start_cc_session(&fx.bus, successor, "lucidos-successor", None).await;
    for (row, column, other) in [
        (successor, "successor_of", old),
        (old, "successor_thread_id", successor),
    ] {
        sqlx::query(&format!(
            "UPDATE thread_summaries SET {column} = $2 WHERE thread_id = $1"
        ))
        .bind(row)
        .bind(other)
        .execute(&fx.pool)
        .await
        .expect("link");
    }
    fx.bus
        .emit(BusEvent::Thread {
            thread_id: old,
            event: ThreadEvent::ThreadArchived,
            meta: EventMeta::NONE,
        })
        .await
        .expect("archive");
    successor
}

#[tokio::test]
async fn a_fix_landed_by_a_successor_closes_the_red() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "a.txt").await;
    let fix_thread = fx.opened.lock().unwrap()[0].thread_id;
    let successor = hand_off(&fx, fix_thread).await;

    let (pre, _) = fx.land_commit("fix.txt").await;
    driver.handle(landed(successor, &pre)).await;
    assert_eq!(
        fx.latest("MainCheckRedClosed").await["reason"],
        "fix_landed"
    );

    let (mut restarted, _rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    assert_ne!(fx.snapshot().state, MainCheckState::Red);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_flaky_fix_thread_that_handed_off_stays_open_until_its_successor_lands() {
    let fx = flaky_fixture().await;
    let (mut driver, mut rx) = fx.driver();
    land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "a.txt").await;
    let flaky_thread = fx.opened.lock().unwrap()[0].thread_id;
    let successor = hand_off(&fx, flaky_thread).await;

    land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "b.txt").await;
    assert_eq!(fx.opened.lock().unwrap().len(), 1, "no second flaky thread");

    let (pre, _) = fx.land_commit("fix.txt").await;
    driver.handle(landed(successor, &pre)).await;
    assert!(fx.snapshot().flaky_fix_thread_id.is_none());
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_deleted_or_archived_flaky_thread_is_closed() {
    for archived in [false, true] {
        let fx = flaky_fixture().await;
        let (mut driver, mut rx) = fx.driver();
        land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "a.txt").await;
        let flaky_thread = fx.opened.lock().unwrap()[0].thread_id;
        if archived {
            start_cc_session(&fx.bus, flaky_thread, "lucidos-flaky", None).await;
            fx.bus
                .emit(BusEvent::Thread {
                    thread_id: flaky_thread,
                    event: ThreadEvent::ThreadArchived,
                    meta: EventMeta::NONE,
                })
                .await
                .expect("archive");
        } else {
            fx.bus
                .emit(BusEvent::System(
                    crate::engine::event_bus::SystemEvent::ThreadsDeleted {
                        thread_ids: vec![flaky_thread],
                        event_count: 0,
                        memory_count: 0,
                        worktrees_removed: 0,
                        widgets_removed: 0,
                        actor: None,
                    },
                ))
                .await
                .expect("delete");
        }

        let (mut restarted, mut rx) = fx.driver();
        restarted.handle(MainCheckMsg::Restore).await;
        assert_eq!(fx.opened.lock().unwrap().len(), 1, "it never comes back");
        assert_eq!(fx.snapshot().flaky_fix_thread_id, None);

        land_and_check(&fx, &mut restarted, &mut rx, Uuid::new_v4(), "b.txt").await;
        {
            let opened = fx.opened.lock().unwrap();
            assert_eq!(opened.len(), 2, "the next flaky pass opens another");
            assert_ne!(opened[1].thread_id, flaky_thread);
        }
        teardown_test_db(&fx.db).await;
    }
}

#[tokio::test]
async fn a_red_with_flaky_tests_opens_only_its_fix_thread() {
    let fx = fixture(&reporting_script_with(
        "fail",
        "Failed: engine.",
        FLAKY_TESTS,
    ))
    .await;
    let (mut driver, mut rx) = fx.driver();
    land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "a.txt").await;
    {
        let opened = fx.opened.lock().unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].reason, EngineReason::MainCheckRed);
    }
    assert_eq!(fx.snapshot().state, MainCheckState::Red);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn restored_red_preserves_history_without_reopening_its_fix() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    run_to_end(&mut driver, &mut rx).await;
    assert_eq!(fx.opened.lock().unwrap().len(), 1);
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, 'snapshot', now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4()).execute(&fx.pool).await.unwrap();
    for _ in 0..2 {
        let (mut restored, _rx) = fx.driver();
        restored.handle(MainCheckMsg::Restore).await;
        assert_eq!(fx.snapshot().state, MainCheckState::Red);
        assert_eq!(
            fx.opened.lock().unwrap().len(),
            1,
            "restored fix authority must not send an old prompt"
        );
    }
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn restored_check_settlement_runs_before_driver_construction() {
    use crate::engine::event_bus::SystemEvent;
    let fx = fixture(&reporting_script("pass", "Passed.")).await;
    fx.bus
        .emit(BusEvent::System(SystemEvent::MainCheckStarted {
            check_id: Uuid::new_v4(),
            from_sha: "before".into(),
            to_sha: "after".into(),
        }))
        .await
        .unwrap();
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, 'snapshot', now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4()).execute(&fx.pool).await.unwrap();
    crate::test_support::refuse_event_type(&fx.pool, "MainCheckAbandoned").await;
    assert!(super::settle_restored_checks(&fx.pool, &fx.bus)
        .await
        .is_err());
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&fx.pool)
        .await
        .unwrap();
    for _ in 0..2 {
        super::settle_restored_checks(&fx.pool, &fx.bus)
            .await
            .unwrap();
    }
    assert_eq!(fx.count("MainCheckAbandoned").await, 1);
    let (mut restored, mut rx) = fx.driver();
    restored.handle(MainCheckMsg::Restore).await;
    assert!(rx.try_recv().is_err());
    assert_eq!(fx.count("MainCheckAbandoned").await, 1);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn restored_linked_check_must_announce_abandonment_before_recovery() {
    use crate::engine::event_bus::SystemEvent;
    use crate::test_support::refuse_event_type;
    let fx = fixture(&reporting_script("pass", "Passed.")).await;
    let check_id = Uuid::new_v4();
    for event in [
        SystemEvent::MainCheckStarted {
            check_id,
            from_sha: "before".into(),
            to_sha: "after".into(),
        },
        SystemEvent::MainCheckRunLinked {
            check_id,
            run_url: RUN_URL.into(),
            branch: RUN_BRANCH.into(),
        },
    ] {
        fx.bus.emit(BusEvent::System(event)).await.unwrap();
    }
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, 'snapshot', now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4()).execute(&fx.pool).await.unwrap();
    refuse_event_type(&fx.pool, "MainCheckAbandoned").await;
    let (mut restored, mut rx) = fx.driver();
    restored.handle(MainCheckMsg::Restore).await;
    assert!(rx.try_recv().is_err());
    assert_eq!(fx.count("MainCheckAbandoned").await, 0);
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&fx.pool)
        .await
        .unwrap();
    for _ in 0..2 {
        restored.handle(MainCheckMsg::Restore).await;
        assert!(rx.try_recv().is_err());
        assert_ne!(fx.snapshot().state, MainCheckState::Running);
    }
    assert_eq!(fx.count("MainCheckAbandoned").await, 1);
    assert!(fx.latest("MainCheckAbandoned").await["reason"]
        .as_str()
        .unwrap()
        .contains("snapshot"));
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn restored_flaky_fix_is_not_prompted_but_fresh_flaky_fix_is() {
    let fx = flaky_fixture().await;
    let (mut driver, mut rx) = fx.driver();
    land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "a.txt").await;
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, 'snapshot', now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4()).execute(&fx.pool).await.unwrap();
    for _ in 0..2 {
        let (mut restored, _rx) = fx.driver();
        restored.handle(MainCheckMsg::Restore).await;
        assert_eq!(fx.opened.lock().unwrap().len(), 1);
    }
    let old_fix = fx.opened.lock().unwrap()[0].thread_id;
    land_and_check(&fx, &mut driver, &mut rx, old_fix, "b.txt").await;
    assert_eq!(fx.opened.lock().unwrap().len(), 2);
    let fresh_fix = fx.opened.lock().unwrap()[1].thread_id;
    start_cc_session(&fx.bus, fresh_fix, "lucidos-flaky", None).await;
    let (mut restored, _rx) = fx.driver();
    restored.handle(MainCheckMsg::Restore).await;
    assert_eq!(fx.opened.lock().unwrap().len(), 2);
    assert!(!restored.repair_waits());
    teardown_test_db(&fx.db).await;
}

async fn finish_waiting(driver: &mut Driver, rx: &mut UnboundedReceiver<MainCheckMsg>) {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let ended = matches!(msg, MainCheckMsg::Ended { .. });
        driver.handle(msg).await;
        if ended {
            break;
        }
    }
}

#[tokio::test]
async fn a_later_pass_closes_the_red_and_starts_no_second_repair() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    assert_eq!(fx.opened.lock().unwrap().len(), 1);
    write_script(&fx.script_dir, &reporting_script("pass", "All passed."));
    let (pre, _) = fx.land_commit("b.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    assert!(!driver.repair_waits());
    assert_eq!(
        fx.latest("MainCheckRedClosed").await["reason"],
        "passed_on_newer_main"
    );
    driver.handle(MainCheckMsg::RefreshRepair).await;
    assert_eq!(fx.opened.lock().unwrap().len(), 1);
    assert_eq!(fx.count("MainCheckRepairStarted").await, 1);
    assert_eq!(fx.count("MainCheckFailed").await, 1);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn durable_repair_provenance_controls_successor_and_child_build_classes() {
    use lucidos_build_slot::SlotClass;
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let root = Uuid::new_v4();
    fx.bus
        .emit(BusEvent::System(
            crate::engine::event_bus::SystemEvent::MainCheckRepairStarted {
                check_id: Uuid::new_v4(),
                fix_thread_id: root,
                started_by: super::MainRepairStartedBy::Auto,
                actor: None,
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        super::repair_build_class(&fx.pool, root).await.unwrap(),
        SlotClass::Background,
        "the durable start controls the first spawn before its thread row exists"
    );
    start_cc_session(&fx.bus, root, "lucidos-repair", None).await;
    let child = Uuid::new_v4();
    start_cc_session(&fx.bus, child, "lucidos-child", None).await;
    sqlx::query("UPDATE thread_summaries SET parent_thread_id=$2 WHERE thread_id=$1")
        .bind(child)
        .bind(root)
        .execute(&fx.pool)
        .await
        .unwrap();
    assert_eq!(
        super::repair_build_class(&fx.pool, root).await.unwrap(),
        SlotClass::Background
    );
    assert_eq!(
        super::repair_build_class(&fx.pool, child).await.unwrap(),
        SlotClass::Background
    );
    let successor = hand_off(&fx, root).await;
    assert_eq!(
        super::repair_build_class(&fx.pool, successor)
            .await
            .unwrap(),
        SlotClass::Background
    );
    let ordinary = Uuid::new_v4();
    start_cc_session(&fx.bus, ordinary, "lucidos-owner", None).await;
    fx.bus
        .emit(BusEvent::System(
            crate::engine::event_bus::SystemEvent::MainCheckRepairStarted {
                check_id: Uuid::new_v4(),
                fix_thread_id: ordinary,
                started_by: super::MainRepairStartedBy::FixNow,
                actor: None,
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        super::repair_build_class(&fx.pool, ordinary).await.unwrap(),
        SlotClass::Ordinary
    );
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn fix_now_fails_closed_when_repair_ownership_cannot_be_read() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    set_main_check(&fx, "another-host").await;
    record_red(&fx, Uuid::new_v4()).await;
    let (mut driver, _rx) = fx.driver();
    driver.handle(MainCheckMsg::Restore).await;
    let owner = fx.snapshot().fix_thread_id;
    fx.hide_events().await;
    let (reply, answer) = tokio::sync::oneshot::channel();
    driver
        .handle(MainCheckMsg::FixNow { actor: None, reply })
        .await;
    assert_eq!(answer.await.unwrap(), Err(CloseRefusal::StateUnread));
    assert!(fx.opened.lock().unwrap().is_empty());
    assert!(
        driver.repair_waits(),
        "a transient read failure keeps the repair waiting"
    );
    assert_eq!(fx.snapshot().fix_thread_id, owner);
    fx.unhide_events().await;
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_fix_now_replacement_owner_survives_restart_and_closes_the_red() {
    use super::snapshot::RepairState;
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    land_and_check(&fx, &mut driver, &mut rx, Uuid::new_v4(), "a.txt").await;
    let first_fix = fx.opened.lock().unwrap()[0].thread_id;
    start_cc_session(&fx.bus, first_fix, "lucidos-fix", None).await;
    fx.bus
        .emit(BusEvent::Thread {
            thread_id: first_fix,
            event: ThreadEvent::ThreadArchived,
            meta: EventMeta::NONE,
        })
        .await
        .expect("archive");

    let (reply, answer) = tokio::sync::oneshot::channel();
    driver
        .handle(MainCheckMsg::FixNow { actor: None, reply })
        .await;
    assert_eq!(answer.await.unwrap(), Ok(()));
    let second_fix = fx.opened.lock().unwrap()[1].thread_id;
    assert_ne!(second_fix, first_fix);
    start_cc_session(&fx.bus, second_fix, "lucidos-fix", None).await;

    let (mut restarted, _rx2) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    let snap = fx.snapshot();
    assert_eq!(snap.state, MainCheckState::Red);
    assert_eq!(snap.fix_thread_id, Some(second_fix));
    let repair = snap.repair.expect("repair snapshot");
    assert_eq!(repair.state, RepairState::Running);
    assert_eq!(repair.fix_thread_id, Some(second_fix));

    let (pre, _) = fx.land_commit("fix.txt").await;
    restarted.handle(landed(second_fix, &pre)).await;
    assert_eq!(
        fx.latest("MainCheckRedClosed").await["reason"],
        "fix_landed"
    );
    assert_eq!(
        fx.latest("MainCheckRedClosed").await["fix_thread_id"],
        second_fix.to_string()
    );
    assert_ne!(fx.snapshot().state, MainCheckState::Red);
    teardown_test_db(&fx.db).await;
}

mod guard_tests {
    #[test]
    fn the_landing_lane_never_waits_on_the_main_check() {
        use crate::test_support::source_scan::production_sources;
        let coupled: Vec<String> = production_sources()
            .into_iter()
            .filter(|(rel, source)| {
                rel.starts_with("engine/landing_lane/")
                    && (source
                        .replace("self.engine.main_check_covers_landing().await", "")
                        .contains("main_check")
                        || source.contains("MainCheck"))
            })
            .map(|(rel, _)| rel)
            .collect();
        assert!(
            coupled.is_empty(),
            "the lane reaches the main check: {coupled:?}"
        );
    }
}

async fn record_red(fx: &Fixture, owner: Uuid) {
    use crate::engine::event_bus::SystemEvent;
    let check_id = Uuid::new_v4();
    for event in [
        SystemEvent::MainCheckStarted {
            check_id,
            from_sha: "a".into(),
            to_sha: "b".into(),
        },
        SystemEvent::MainCheckFailed {
            check_id,
            summary: "Failed: engine.".into(),
            tail: String::new(),
            failures: Vec::new(),
            run_url: None,
            fix_thread_id: owner,
            superseded_by_fix: None,
        },
    ] {
        fx.bus.emit(BusEvent::System(event)).await.unwrap();
    }
}

#[tokio::test]
async fn a_red_under_here_starts_its_repair_at_once() {
    use super::snapshot::RepairState;
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    let owner = fx.snapshot().fix_thread_id.unwrap();
    {
        let opened = fx.opened.lock().unwrap();
        assert_eq!(opened.len(), 1, "the red opened its repair without Fix now");
        assert_eq!(opened[0].thread_id, owner);
    }
    assert_eq!(fx.count("MainCheckRepairStarted").await, 1);
    assert_eq!(
        fx.latest("MainCheckRepairStarted").await["started_by"],
        "auto",
        "an automatic start keeps the background build class"
    );
    assert_eq!(fx.count("NotificationCreated").await, 0);
    assert_eq!(fx.snapshot().repair.unwrap().state, RepairState::Running);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_restored_red_under_here_starts_its_repair_without_a_notice() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let owner = Uuid::new_v4();
    record_red(&fx, owner).await;
    let (mut restored, _rx) = fx.driver();
    restored.handle(MainCheckMsg::Restore).await;
    assert_eq!(fx.opened.lock().unwrap().len(), 1);
    assert_eq!(fx.opened.lock().unwrap()[0].thread_id, owner);
    assert_eq!(
        fx.latest("MainCheckRepairStarted").await["started_by"],
        "auto"
    );
    assert_eq!(fx.count("NotificationCreated").await, 0);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn other_settings_start_nothing_until_fix_now() {
    for (setting, value) in [
        ("off", MainCheckSetting::Off),
        ("another-host", MainCheckSetting::AnotherHost),
    ] {
        let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
        set_main_check(&fx, setting).await;
        record_red(&fx, Uuid::new_v4()).await;
        let (mut driver, _rx) = fx.driver();
        driver.handle(MainCheckMsg::Restore).await;
        driver.handle(MainCheckMsg::SettingChanged).await;
        assert!(fx.opened.lock().unwrap().is_empty(), "{setting}");
        assert_eq!(fx.count("MainCheckRepairStarted").await, 0, "{setting}");
        assert_eq!(fx.count("NotificationCreated").await, 0, "{setting}");
        assert_eq!(
            fx.snapshot().repair.unwrap().waiting_on,
            vec![value.idle_reason().unwrap()]
        );
        let (reply, answer) = tokio::sync::oneshot::channel();
        driver
            .handle(MainCheckMsg::FixNow { actor: None, reply })
            .await;
        assert_eq!(answer.await.unwrap(), Ok(()), "{setting}");
        assert_eq!(fx.opened.lock().unwrap().len(), 1, "{setting}");
        assert_eq!(
            fx.latest("MainCheckRepairStarted").await["started_by"],
            "fix-now"
        );
        teardown_test_db(&fx.db).await;
    }
}

#[tokio::test]
async fn switching_to_here_starts_a_waiting_repair_at_once() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    set_main_check(&fx, "another-host").await;
    record_red(&fx, Uuid::new_v4()).await;
    let (mut driver, _rx) = fx.driver();
    driver.handle(MainCheckMsg::Restore).await;
    assert!(fx.opened.lock().unwrap().is_empty());
    set_main_check(&fx, "here").await;
    driver.handle(MainCheckMsg::SettingChanged).await;
    assert_eq!(fx.opened.lock().unwrap().len(), 1);
    assert_eq!(
        fx.latest("MainCheckRepairStarted").await["started_by"],
        "auto"
    );
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_continued_red_reuses_its_running_repair() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    for file in ["a.txt", "b.txt"] {
        let (pre, _) = fx.land_commit(file).await;
        driver.handle(landed(Uuid::new_v4(), &pre)).await;
        finish_waiting(&mut driver, &mut rx).await;
    }
    assert_eq!(fx.opened.lock().unwrap().len(), 1, "never a second repair");
    assert_eq!(fx.count("MainCheckRepairStarted").await, 1);
    let owners: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload->'data'->'fix_thread_id' FROM events \
         WHERE event_type = 'MainCheckFailed' ORDER BY sequence",
    )
    .fetch_all(&fx.pool)
    .await
    .unwrap();
    assert_eq!(owners.len(), 2);
    assert_eq!(owners[0], owners[1]);
    assert_eq!(
        owners[0],
        serde_json::json!(fx.opened.lock().unwrap()[0].thread_id)
    );
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn an_unrecorded_automatic_start_opens_nothing_and_says_why() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    crate::test_support::refuse_event_type(&fx.pool, "MainCheckRepairStarted").await;
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    assert!(fx.opened.lock().unwrap().is_empty());
    assert!(driver.repair_admits(), "the retry stays armed");
    assert_eq!(
        fx.snapshot().repair.unwrap().waiting_on,
        vec!["workspace state unavailable"]
    );
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&fx.pool)
        .await
        .unwrap();
    driver.handle(MainCheckMsg::SettingChanged).await;
    assert_eq!(fx.opened.lock().unwrap().len(), 1);
    assert_eq!(fx.count("MainCheckRepairStarted").await, 1);
    teardown_test_db(&fx.db).await;
}

async fn archive(fx: &Fixture, thread_id: Uuid) {
    fx.bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ThreadArchived,
            meta: EventMeta::NONE,
        })
        .await
        .expect("archive");
}

#[tokio::test]
async fn a_setting_saved_before_the_driver_reads_it_stops_an_automatic_start() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    crate::test_support::refuse_event_type(&fx.pool, "MainCheckRepairStarted").await;
    record_red(&fx, Uuid::new_v4()).await;
    let (mut driver, _rx) = fx.driver();
    driver.handle(MainCheckMsg::Restore).await;
    assert!(
        driver.repair_admits(),
        "the failed start keeps the retry armed"
    );
    set_main_check(&fx, "off").await;
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&fx.pool)
        .await
        .unwrap();
    driver.handle(MainCheckMsg::RefreshRepair).await;
    assert!(fx.opened.lock().unwrap().is_empty());
    assert_eq!(fx.count("MainCheckRepairStarted").await, 0);
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_verdict_missing_from_the_log_starts_no_repair() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    crate::test_support::refuse_event_type(&fx.pool, "MainCheckFailed").await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    assert_eq!(fx.snapshot().state, MainCheckState::Red);
    assert!(fx.opened.lock().unwrap().is_empty());
    assert_eq!(fx.count("MainCheckRepairStarted").await, 0);
    assert_eq!(
        fx.snapshot().repair.unwrap().waiting_on,
        vec!["workspace state unavailable"]
    );
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_fix_thread_that_failed_to_open_waits_for_fix_now() {
    use super::snapshot::RepairState;
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    let owner = fx.opened.lock().unwrap()[0].thread_id;
    driver
        .handle(MainCheckMsg::RepairOpenFailed {
            thread_id: owner,
            reason: "spawn refused".into(),
        })
        .await;
    let repair = fx.snapshot().repair.unwrap();
    assert_eq!(repair.state, RepairState::Waiting);
    assert_eq!(
        repair.waiting_on,
        vec!["the repair thread failed: spawn refused"]
    );
    assert!(!driver.repair_admits(), "no automatic retry loop");
    driver.handle(MainCheckMsg::RefreshRepair).await;
    assert_eq!(fx.opened.lock().unwrap().len(), 1);
    let (reply, answer) = tokio::sync::oneshot::channel();
    driver
        .handle(MainCheckMsg::FixNow { actor: None, reply })
        .await;
    assert_eq!(answer.await.unwrap(), Ok(()));
    assert_eq!(fx.opened.lock().unwrap().len(), 2);
    assert_eq!(
        fx.latest("MainCheckRepairStarted").await["started_by"],
        "fix-now"
    );
    teardown_test_db(&fx.db).await;
}

#[test]
fn an_archive_or_delete_wakes_the_driver_to_reread_its_repair() {
    use super::driver_wake_of;
    use crate::engine::event_bus::SystemEvent;
    for event in [ThreadEvent::ThreadArchived, ThreadEvent::ThreadUnarchived] {
        let frame = BusEvent::Thread {
            thread_id: Uuid::new_v4(),
            event,
            meta: EventMeta::NONE,
        };
        assert!(matches!(
            driver_wake_of(&frame, &|| None),
            Some(MainCheckMsg::RefreshRepair)
        ));
    }
    let deleted = BusEvent::System(SystemEvent::ThreadsDeleted {
        thread_ids: vec![Uuid::new_v4()],
        event_count: 0,
        memory_count: 0,
        worktrees_removed: 0,
        widgets_removed: 0,
        actor: None,
    });
    assert!(matches!(
        driver_wake_of(&deleted, &|| None),
        Some(MainCheckMsg::RefreshRepair)
    ));
    let saved = BusEvent::Thread {
        thread_id: Uuid::new_v4(),
        event: ThreadEvent::ThreadSaved,
        meta: EventMeta::NONE,
    };
    assert!(driver_wake_of(&saved, &|| None).is_none());
}

#[test]
fn a_repair_turn_that_failed_aborted_or_continued_wakes_the_driver() {
    use super::driver_wake_of;
    let owner = Uuid::new_v4();
    let watchdog_eviction = ThreadEvent::ResponseAborted {
        text: String::new(),
        images: Vec::new(),
        model: None,
        reasoning_effort: None,
        cause: crate::engine::thread_events::AbortCause::SafetyNet,
    };
    let turns = [
        ThreadEvent::ResponseFailed {
            error: "agent exited".into(),
            spend_cap: None,
            agent_exit: None,
            provider_error: None,
        },
        watchdog_eviction,
        crate::test_support::message_received("Try again."),
        ThreadEvent::ContinuationStarted {
            branch: String::new(),
            origin: None,
            reason: None,
            resumed_abort_id: None,
        },
    ];
    for event in turns {
        let frame = |thread_id| BusEvent::Thread {
            thread_id,
            event: event.clone(),
            meta: EventMeta::NONE,
        };
        assert!(matches!(
            driver_wake_of(&frame(owner), &|| Some(owner)),
            Some(MainCheckMsg::RefreshRepair)
        ));
        assert!(
            driver_wake_of(&frame(Uuid::new_v4()), &|| Some(owner)).is_none(),
            "another thread's turn must not wake the driver"
        );
    }
}

#[tokio::test]
async fn an_archived_running_repair_reads_as_no_repair_on_refresh() {
    use super::snapshot::RepairState;
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    let owner = fx.opened.lock().unwrap()[0].thread_id;
    start_cc_session(&fx.bus, owner, "lucidos-fix", None).await;
    archive(&fx, owner).await;
    driver.handle(MainCheckMsg::RefreshRepair).await;
    assert_eq!(fx.snapshot().repair.unwrap().state, RepairState::None);
    assert_eq!(fx.opened.lock().unwrap().len(), 1, "archived stays gone");
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_failed_fix_now_does_not_fall_through_to_an_automatic_start() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let first = Uuid::new_v4();
    record_red(&fx, first).await;
    start_cc_session(&fx.bus, first, "lucidos-fix", None).await;
    archive(&fx, first).await;
    let (mut driver, _rx) = fx.driver();
    driver.handle(MainCheckMsg::Restore).await;
    assert!(fx.opened.lock().unwrap().is_empty());
    sqlx::query(
        "CREATE FUNCTION refuse_fix_now() RETURNS trigger AS $$ BEGIN \
         IF NEW.event_type = 'MainCheckRepairStarted' \
            AND NEW.payload->'data'->>'started_by' = 'fix-now' \
         THEN RAISE EXCEPTION 'refused'; END IF; RETURN NEW; END $$ LANGUAGE plpgsql",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_fix_now BEFORE INSERT ON events \
         FOR EACH ROW EXECUTE FUNCTION refuse_fix_now()",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
    let (reply, answer) = tokio::sync::oneshot::channel();
    driver
        .handle(MainCheckMsg::FixNow { actor: None, reply })
        .await;
    assert_eq!(answer.await.unwrap(), Err(CloseRefusal::StateUnread));
    assert!(
        fx.opened.lock().unwrap().is_empty(),
        "the owner's refused Fix now must not open the repair as automatic"
    );
    assert_eq!(fx.count("MainCheckRepairStarted").await, 0);
    sqlx::query("DROP TRIGGER refuse_fix_now ON events")
        .execute(&fx.pool)
        .await
        .unwrap();
    assert!(
        !driver.repair_admits(),
        "no retry timer for the replacement"
    );
    driver.handle(MainCheckMsg::RefreshRepair).await;
    assert!(
        fx.opened.lock().unwrap().is_empty(),
        "a later message must not start the replacement either"
    );
    teardown_test_db(&fx.db).await;
}

async fn fail_turn(fx: &Fixture, thread_id: Uuid, error: &str) {
    for event in [
        crate::test_support::message_received("Fix main."),
        ThreadEvent::ResponseFailed {
            error: error.into(),
            spend_cap: None,
            agent_exit: None,
            provider_error: None,
        },
    ] {
        fx.bus
            .emit(BusEvent::Thread {
                thread_id,
                event,
                meta: EventMeta::NONE,
            })
            .await
            .expect("failed turn");
    }
}

#[tokio::test]
async fn a_repair_whose_turn_failed_waits_for_fix_now_across_a_restart() {
    use super::snapshot::RepairState;
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    let owner = fx.opened.lock().unwrap()[0].thread_id;
    start_cc_session(&fx.bus, owner, "lucidos-fix", None).await;
    fail_turn(&fx, owner, "worktree refused").await;
    driver
        .handle(MainCheckMsg::RepairOpenFailed {
            thread_id: owner,
            reason: "worktree refused".into(),
        })
        .await;
    driver.handle(MainCheckMsg::RefreshRepair).await;
    let repair = fx.snapshot().repair.unwrap();
    assert_eq!(
        repair.state,
        RepairState::Waiting,
        "the turn's failure stays"
    );
    assert_eq!(
        repair.waiting_on,
        vec!["the repair thread failed: worktree refused"]
    );
    assert!(!driver.repair_admits());
    let (mut restarted, _rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    assert_eq!(
        fx.opened.lock().unwrap().len(),
        1,
        "a restart starts nothing"
    );
    assert!(!restarted.repair_admits());
    let (reply, answer) = tokio::sync::oneshot::channel();
    restarted
        .handle(MainCheckMsg::FixNow { actor: None, reply })
        .await;
    assert_eq!(answer.await.unwrap(), Ok(()));
    {
        let opened = fx.opened.lock().unwrap();
        assert_eq!(opened.len(), 2, "Fix now prompts the failed thread again");
        assert_eq!(opened[1].thread_id, owner);
    }
    assert_eq!(
        fx.snapshot().repair.unwrap().state,
        RepairState::Running,
        "the old failure must not stop the new prompt"
    );
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn continuing_a_failed_repair_by_hand_makes_it_run_again() {
    use super::snapshot::RepairState;
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    set_main_check(&fx, "off").await;
    let owner = Uuid::new_v4();
    record_red(&fx, owner).await;
    start_cc_session(&fx.bus, owner, "lucidos-fix", None).await;
    fail_turn(&fx, owner, "model refused").await;
    let (mut driver, _rx) = fx.driver();
    driver.handle(MainCheckMsg::Restore).await;
    assert_eq!(
        fx.snapshot().repair.unwrap().waiting_on,
        vec!["the repair thread failed: model refused"],
        "the failure outranks the setting's reason"
    );
    fx.bus
        .emit(BusEvent::Thread {
            thread_id: owner,
            event: crate::test_support::message_received("Try again."),
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();
    driver.handle(MainCheckMsg::RefreshRepair).await;
    let repair = fx.snapshot().repair.unwrap();
    assert_eq!(repair.state, RepairState::Running);
    assert!(repair.waiting_on.is_empty(), "{:?}", repair.waiting_on);
    assert!(fx.opened.lock().unwrap().is_empty());
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_running_repair_whose_later_turn_fails_waits_for_fix_now() {
    use super::snapshot::RepairState;
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    let owner = fx.opened.lock().unwrap()[0].thread_id;
    start_cc_session(&fx.bus, owner, "lucidos-fix", None).await;
    driver.handle(MainCheckMsg::RefreshRepair).await;
    assert_eq!(fx.snapshot().repair.unwrap().state, RepairState::Running);
    fail_turn(&fx, owner, "agent exited").await;
    driver.handle(MainCheckMsg::RefreshRepair).await;
    let repair = fx.snapshot().repair.unwrap();
    assert_eq!(
        repair.state,
        RepairState::Waiting,
        "no spawn-error callback"
    );
    assert_eq!(
        repair.waiting_on,
        vec!["the repair thread failed: agent exited"]
    );
    let (reply, answer) = tokio::sync::oneshot::channel();
    driver
        .handle(MainCheckMsg::FixNow { actor: None, reply })
        .await;
    assert_eq!(answer.await.unwrap(), Ok(()));
    {
        let opened = fx.opened.lock().unwrap();
        assert_eq!(opened.len(), 2, "Fix now prompts the failed repair again");
        assert_eq!(opened[1].thread_id, owner);
    }
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_fix_now_a_restart_cut_before_its_prompt_landed_waits_for_fix_now() {
    use super::snapshot::RepairState;
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    let owner = fx.opened.lock().unwrap()[0].thread_id;
    start_cc_session(&fx.bus, owner, "lucidos-fix", None).await;
    fail_turn(&fx, owner, "agent exited").await;
    driver.handle(MainCheckMsg::RefreshRepair).await;
    let (reply, answer) = tokio::sync::oneshot::channel();
    driver
        .handle(MainCheckMsg::FixNow { actor: None, reply })
        .await;
    assert_eq!(answer.await.unwrap(), Ok(()));
    driver.handle(MainCheckMsg::RefreshRepair).await;
    assert_eq!(
        fx.snapshot().repair.unwrap().state,
        RepairState::Running,
        "this process's start masks the older failure until its prompt lands"
    );
    let (mut restarted, _rx) = fx.driver();
    restarted.handle(MainCheckMsg::Restore).await;
    let repair = fx.snapshot().repair.unwrap();
    assert_eq!(
        repair.state,
        RepairState::Waiting,
        "the prompt never landed"
    );
    assert_eq!(
        repair.waiting_on,
        vec!["the repair thread failed: agent exited"]
    );
    let (reply, answer) = tokio::sync::oneshot::channel();
    restarted
        .handle(MainCheckMsg::FixNow { actor: None, reply })
        .await;
    assert_eq!(answer.await.unwrap(), Ok(()));
    assert_eq!(fx.opened.lock().unwrap().len(), 3, "Fix now prompts again");
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_refused_fix_now_holds_back_no_later_red_verdict() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    let archived = fx.opened.lock().unwrap()[0].thread_id;
    start_cc_session(&fx.bus, archived, "lucidos-fix", None).await;
    archive(&fx, archived).await;
    driver.handle(MainCheckMsg::RefreshRepair).await;
    crate::test_support::refuse_event_type(&fx.pool, "MainCheckRepairStarted").await;
    let (reply, answer) = tokio::sync::oneshot::channel();
    driver
        .handle(MainCheckMsg::FixNow { actor: None, reply })
        .await;
    assert_eq!(answer.await.unwrap(), Err(CloseRefusal::StateUnread));
    sqlx::query("DROP TRIGGER refuse_event ON events")
        .execute(&fx.pool)
        .await
        .unwrap();
    assert!(!driver.repair_admits());
    let (pre, _) = fx.land_commit("b.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    {
        let opened = fx.opened.lock().unwrap();
        assert_eq!(opened.len(), 2, "the new red verdict starts its repair");
        assert_ne!(opened[1].thread_id, archived);
    }
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn an_unreadable_setting_starts_no_automatic_repair() {
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    crate::test_support::refuse_event_type(&fx.pool, "MainCheckRepairStarted").await;
    record_red(&fx, Uuid::new_v4()).await;
    let (mut driver, _rx) = fx.driver();
    driver.handle(MainCheckMsg::Restore).await;
    assert!(driver.repair_admits(), "the cached setting is here");
    for statement in [
        "DROP TRIGGER refuse_event ON events",
        "ALTER TABLE preferences RENAME TO preferences_hidden",
    ] {
        sqlx::query(statement).execute(&fx.pool).await.unwrap();
    }
    driver.handle(MainCheckMsg::RefreshRepair).await;
    assert!(fx.opened.lock().unwrap().is_empty());
    assert_eq!(fx.count("MainCheckRepairStarted").await, 0);
    assert_eq!(
        fx.snapshot().repair.unwrap().waiting_on,
        vec!["workspace state unavailable"]
    );
    sqlx::query("ALTER TABLE preferences_hidden RENAME TO preferences")
        .execute(&fx.pool)
        .await
        .unwrap();
    teardown_test_db(&fx.db).await;
}

#[tokio::test]
async fn a_recovered_repair_drops_its_stale_waiting_reason() {
    use super::snapshot::RepairState;
    let fx = fixture(&reporting_script("fail", "Failed: engine.")).await;
    crate::test_support::refuse_event_type(&fx.pool, "MainCheckRepairStarted").await;
    let (mut driver, mut rx) = fx.driver();
    let (pre, _) = fx.land_commit("a.txt").await;
    driver.handle(landed(Uuid::new_v4(), &pre)).await;
    finish_waiting(&mut driver, &mut rx).await;
    assert_eq!(
        fx.snapshot().repair.unwrap().waiting_on,
        vec!["workspace state unavailable"]
    );
    let owner = fx.snapshot().fix_thread_id.unwrap();
    start_cc_session(&fx.bus, owner, "lucidos-fix", None).await;
    driver.handle(MainCheckMsg::RefreshRepair).await;
    let repair = fx.snapshot().repair.unwrap();
    assert_eq!(repair.state, RepairState::Running);
    assert!(repair.waiting_on.is_empty(), "{:?}", repair.waiting_on);
    teardown_test_db(&fx.db).await;
}

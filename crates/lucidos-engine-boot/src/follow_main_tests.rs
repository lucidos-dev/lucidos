use super::{
    follow_round, should_spawn_follow_main, wait_for_next_round, Follower, HANDED_OFF_POLL,
};
use crate::engine::follow_main::{async_trait, FollowHost};
use lucidos_core::engine::git_ops::{FollowOutcome, LandingOrder};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

const WOKEN_WITHIN: Duration = Duration::from_secs(5);

#[tokio::test]
async fn a_nudge_ends_the_wait_before_the_interval() {
    let host = Arc::new(StubHost::default());
    let waiting = tokio::spawn({
        let host = host.clone();
        async move { wait_for_next_round(host.as_ref()).await }
    });
    tokio::task::yield_now().await;
    host.nudge.notify_one();
    tokio::time::timeout(WOKEN_WITHIN, waiting)
        .await
        .expect("the nudge woke the follow task")
        .unwrap();
}

#[tokio::test]
async fn a_nudge_during_a_round_buys_one_more_round() {
    let host = StubHost::default();
    host.nudge.notify_one();
    tokio::time::timeout(WOKEN_WITHIN, wait_for_next_round(&host))
        .await
        .expect("the kept nudge ended the wait");
}

#[tokio::test(start_paused = true)]
async fn a_change_waiting_on_another_lander_shortens_the_wait() {
    let host = StubHost::default();
    host.handed_off.store(true, Ordering::SeqCst);
    let started = tokio::time::Instant::now();
    wait_for_next_round(&host).await;
    assert_eq!(started.elapsed(), HANDED_OFF_POLL);
}

#[tokio::test(start_paused = true)]
async fn a_change_handed_off_mid_wait_shortens_it() {
    let host = Arc::new(StubHost::default());
    let started = tokio::time::Instant::now();
    let waiting = tokio::spawn({
        let host = host.clone();
        async move { wait_for_next_round(host.as_ref()).await }
    });
    tokio::time::sleep(HANDED_OFF_POLL * 3 / 2).await;
    host.handed_off.store(true, Ordering::SeqCst);
    waiting.await.unwrap();
    assert_eq!(started.elapsed(), HANDED_OFF_POLL * 2);
}

#[tokio::test(start_paused = true)]
async fn with_nothing_handed_off_the_wait_lasts_the_interval() {
    let host = StubHost::default();
    let started = tokio::time::Instant::now();
    wait_for_next_round(&host).await;
    assert_eq!(started.elapsed(), host.follow_interval().await);
}

#[derive(Default)]
struct StubHost {
    handed_off: std::sync::atomic::AtomicBool,
    order: Mutex<Option<LandingOrder>>,
    follows: AtomicUsize,
    answered: AtomicUsize,
    builds: AtomicUsize,
    manual_builds: std::sync::atomic::AtomicBool,
    refusals: Mutex<Vec<String>>,
    followed: Mutex<Vec<(String, String)>>,
    settled_before_build: AtomicUsize,
    nudge: Notify,
}

#[async_trait]
impl FollowHost for StubHost {
    fn follow_repo(&self) -> &Path {
        self.follows.fetch_add(1, Ordering::SeqCst);
        Path::new("/nowhere")
    }

    async fn follow_interval(&self) -> Duration {
        Duration::from_secs(3600)
    }

    async fn automatic_builds_enabled(&self) -> bool {
        !self.manual_builds.load(Ordering::SeqCst)
    }

    async fn landing_order(&self) -> LandingOrder {
        let order = self.order.lock().unwrap().clone();
        order.unwrap_or(LandingOrder::OriginFirst)
    }

    fn follow_nudge(&self) -> &Notify {
        &self.nudge
    }

    async fn changes_handed_off(&self) -> bool {
        self.handed_off.load(Ordering::SeqCst)
    }

    fn origin_answered(&self) {
        self.answered.fetch_add(1, Ordering::SeqCst);
    }

    async fn start_build(self: &Arc<Self>) {
        self.builds.fetch_add(1, Ordering::SeqCst);
    }

    async fn follow_refused(&self, reason: String) {
        self.refusals.lock().unwrap().push(reason);
    }

    async fn main_followed(&self, from: String, to: String) {
        self.followed.lock().unwrap().push((from, to));
    }

    async fn settle_main(&self) {
        if self.builds.load(Ordering::SeqCst) == 0 {
            self.settled_before_build.fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn followed() -> FollowOutcome {
    FollowOutcome::Followed {
        from: "a".into(),
        to: "b".into(),
    }
}

#[tokio::test]
async fn a_followed_main_starts_a_build_and_wakes_the_lane() {
    let host = Arc::new(StubHost::default());
    let mut follower = Follower::default();
    follower.react(&host, followed()).await;
    assert_eq!(
        *host.followed.lock().unwrap(),
        vec![("a".to_string(), "b".to_string())]
    );
    assert_eq!(host.settled_before_build.load(Ordering::SeqCst), 1);
    assert_eq!(host.builds.load(Ordering::SeqCst), 1);
    assert_eq!(host.answered.load(Ordering::SeqCst), 1);
    assert!(host.refusals.lock().unwrap().is_empty());
}

#[tokio::test]
async fn manual_mode_keeps_following_and_nudging_without_builds() {
    let host = Arc::new(StubHost::default());
    host.manual_builds.store(true, Ordering::SeqCst);
    let mut follower = Follower::default();
    for _ in 0..3 {
        host.nudge.notify_one();
        tokio::time::timeout(WOKEN_WITHIN, wait_for_next_round(host.as_ref()))
            .await
            .unwrap();
        follower.react(&host, followed()).await;
    }
    assert_eq!(host.builds.load(Ordering::SeqCst), 0);
    assert_eq!(host.answered.load(Ordering::SeqCst), 3);
    host.manual_builds.store(false, Ordering::SeqCst);
    follower.react(&host, followed()).await;
    assert_eq!(host.builds.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn only_an_answer_from_origin_wakes_the_lane() {
    let host = Arc::new(StubHost::default());
    let mut follower = Follower::default();
    follower.react(&host, FollowOutcome::NoOrigin).await;
    follower
        .react(&host, FollowOutcome::Unreachable("offline".into()))
        .await;
    assert_eq!(host.answered.load(Ordering::SeqCst), 0);
    follower.react(&host, FollowOutcome::UpToDate).await;
    assert_eq!(host.answered.load(Ordering::SeqCst), 1);
    assert_eq!(host.builds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn only_a_paired_engine_follows_origin() {
    let host = Arc::new(StubHost::default());
    let mut follower = Follower::default();
    follow_round(&host, &mut follower).await;
    assert_eq!(host.settled_before_build.load(Ordering::SeqCst), 1);
    assert_eq!(host.follows.load(Ordering::SeqCst), 1);

    *host.order.lock().unwrap() = Some(LandingOrder::LocalFirst);
    follow_round(&host, &mut follower).await;
    assert_eq!(host.follows.load(Ordering::SeqCst), 1);
    assert_eq!(host.answered.load(Ordering::SeqCst), 1);

    *host.order.lock().unwrap() = Some(LandingOrder::Unknown("down".into()));
    follow_round(&host, &mut follower).await;
    assert_eq!(host.follows.load(Ordering::SeqCst), 1);
    assert_eq!(host.answered.load(Ordering::SeqCst), 1);
    assert!(host.refusals.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_refusal_is_reported_once_until_it_clears() {
    let host = Arc::new(StubHost::default());
    let mut follower = Follower::default();
    let refused = || FollowOutcome::Refused("diverged".into());
    follower.react(&host, refused()).await;
    follower.react(&host, refused()).await;
    assert_eq!(*host.refusals.lock().unwrap(), vec!["diverged".to_string()]);
    assert_eq!(host.answered.load(Ordering::SeqCst), 2);
    follower.react(&host, FollowOutcome::UpToDate).await;
    follower.react(&host, refused()).await;
    assert_eq!(host.refusals.lock().unwrap().len(), 2);
    assert_eq!(host.builds.load(Ordering::SeqCst), 0);
}

#[test]
fn should_spawn_follow_main_skips_packaged_and_origin_isolated_engines() {
    assert!(should_spawn_follow_main(false, false));
    assert!(!should_spawn_follow_main(true, false));
    assert!(!should_spawn_follow_main(false, true));
    assert!(!should_spawn_follow_main(true, true));
}

#[test]
fn follower_never_restarts_the_engine() {
    let source = include_str!("follow_main.rs");
    let code = source.split("#[cfg(test)]").next().unwrap();
    for forbidden in ["restart", "request_switch", "exit("] {
        let calls = code
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .any(|l| l.contains(forbidden));
        assert!(!calls, "follow_main.rs must not call {forbidden}");
    }
}

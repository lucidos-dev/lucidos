mod driver;
mod fix_thread;
mod recovery;
mod runner;
mod snapshot;
mod state;

pub use crate::engine::ports::landing::{
    repair_build_class, CloseRefusal, FailedTest, MainCheckSetting, MainCheckSnapshot,
    MainRepairStartedBy, RedCloseReason,
};
pub(crate) use driver::MainCheckMsg;
use driver::REPAIR_RETRY;
pub(crate) use runner::RunnerSlot;

use std::sync::Arc;

use tokio::sync::broadcast::error::RecvError;

use crate::engine::event_bus::{BusEvent, EmittedEvent, LagReplay, ReplayScope, SystemEvent};
use crate::engine::thread_events::{MessageOrigin, ThreadEvent};
use crate::engine::LandingServiceImpl;
use driver::{Driver, DriverHooks, DriverSetup};
use runner::MainCheckCommand;

const MAIN_CHECK_SCRIPT: &str = "scripts/main-check.sh";

/// INVARIANT: The event types [`landing_of`] reads a landing from. The landing feed
/// replays only these after a lag.
const LANDING_EVENT_TYPES: [&str; 3] = ["ChangeApplied", "MainFollowed", "RemoteChangesLanded"];

pub(crate) fn landing_of(event: &BusEvent) -> Option<MainCheckMsg> {
    match event {
        BusEvent::Thread {
            thread_id,
            event:
                ThreadEvent::ChangeApplied {
                    landing_merge_sha: Some(_),
                    pre_merge_sha,
                    ..
                },
            ..
        } => Some(MainCheckMsg::Landed {
            thread_id: Some(*thread_id),
            pre_sha: pre_merge_sha.clone(),
        }),
        BusEvent::System(
            SystemEvent::MainFollowed { from_sha, .. }
            | SystemEvent::RemoteChangesLanded { from_sha, .. },
        ) => Some(MainCheckMsg::Landed {
            thread_id: None,
            pre_sha: Some(from_sha.clone()),
        }),
        _ => None,
    }
}

/// INVARIANT: The bus events that change what the driver reads besides landings:
/// the setting, and the archive or delete trace of a repair thread. A turn of the
/// repair thread that failed or was aborted, or that the maintainer continued,
/// also counts.
fn driver_wake_of(
    event: &BusEvent,
    repair_owner: &dyn Fn() -> Option<uuid::Uuid>,
) -> Option<MainCheckMsg> {
    match event {
        BusEvent::System(SystemEvent::PreferencesChanged { key, .. })
            if key == crate::core::prefs::MAIN_CHECK.key() =>
        {
            Some(MainCheckMsg::SettingChanged)
        }
        BusEvent::System(SystemEvent::ThreadsDeleted { .. })
        | BusEvent::Thread {
            event: ThreadEvent::ThreadArchived | ThreadEvent::ThreadUnarchived,
            ..
        } => Some(MainCheckMsg::RefreshRepair),
        BusEvent::Thread {
            thread_id,
            event:
                ThreadEvent::ResponseFailed { .. }
                | ThreadEvent::ResponseAborted { .. }
                | ThreadEvent::MessageReceived { .. }
                | ThreadEvent::ContinuationStarted { .. },
            ..
        } if repair_owner() == Some(*thread_id) => Some(MainCheckMsg::RefreshRepair),
        _ => None,
    }
}

async fn forward_landings(
    received: Result<EmittedEvent, RecvError>,
    replay: &mut LagReplay,
    pool: &sqlx::PgPool,
    notify: impl Fn(MainCheckMsg),
) -> bool {
    let Some(frames) = replay.read(received, pool).await else {
        return false;
    };
    for msg in frames.iter().filter_map(|frame| landing_of(&frame.typed)) {
        notify(msg);
    }
    true
}

impl LandingServiceImpl {
    pub(crate) fn notify_main_check(&self, msg: MainCheckMsg) {
        if self.state.main_check_tx.send(msg).is_err() {
            log_legacy!("[MainCheck] driver gone, dropping a message");
        }
    }

    /// INVARIANT: Evaluate coverage before carrying a certificate into a landing.
    pub(crate) async fn main_check_covers_landing(&self) -> bool {
        match crate::core::prefs::MAIN_CHECK.try_read(self.pool()).await {
            Ok(stored) => match MainCheckSetting::effective(
                self.machine_made_workspace,
                stored.as_deref(),
                true,
            ) {
                MainCheckSetting::AnotherHost => true,
                MainCheckSetting::Off => false,
                MainCheckSetting::Here => {
                    let repo = self.repo_root();
                    driver::unavailable_reason(repo, &repo.join(MAIN_CHECK_SCRIPT))
                        .await
                        .is_none()
                }
            },
            Err(error) => {
                log_legacy!("[MainCheck] cannot verify landing coverage: {}", error);
                false
            }
        }
    }

    pub fn main_check_snapshot(&self) -> MainCheckSnapshot {
        match self.state.main_check_snapshot.read() {
            Ok(snapshot) => snapshot.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn main_check_repair_owner(&self) -> Option<uuid::Uuid> {
        let owner_of = |snapshot: &MainCheckSnapshot| {
            snapshot
                .repair
                .as_ref()
                .and_then(|repair| repair.fix_thread_id)
        };
        match self.state.main_check_snapshot.read() {
            Ok(snapshot) => owner_of(&snapshot),
            Err(poisoned) => owner_of(&poisoned.into_inner()),
        }
    }

    pub async fn close_main_check_red(
        &self,
        actor: Option<MessageOrigin>,
    ) -> Result<Result<(), CloseRefusal>, String> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.notify_main_check(MainCheckMsg::Close { actor, reply });
        answer
            .await
            .map_err(|_| "The main check stopped before it answered.".to_string())
    }

    pub async fn fix_main_now(
        &self,
        actor: Option<MessageOrigin>,
    ) -> Result<Result<(), CloseRefusal>, String> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.notify_main_check(MainCheckMsg::FixNow { actor, reply });
        answer
            .await
            .map_err(|_| "The main check stopped before it answered.".to_string())
    }

    pub fn start_main_check_driver(self: &Arc<Self>) {
        let Some(mut rx) = self.take_main_check_rx() else {
            log_legacy!("[MainCheck] driver receiver missing, main check not started");
            return;
        };
        let repo_root = self.repo_root().to_path_buf();
        let setup = DriverSetup {
            pool: self.pool().clone(),
            bus: self.event_bus.clone(),
            command: MainCheckCommand {
                program: repo_root.join(MAIN_CHECK_SCRIPT),
                cwd: repo_root.clone(),
            },
            repo_root,
            machine_made: self.machine_made_workspace,
            workspace_name: self.engine().workspace_name(),
            tx: self.state.main_check_tx.clone(),
            runner: self.state.main_check_runner.clone(),
        };
        let opener = self.clone();
        let publisher = self.clone();
        let hooks = DriverHooks {
            open_fix_thread: Box::new(move |opening| {
                let notifier = opener.clone();
                let thread_id = opening.thread_id;
                let core = opener.engine();
                core.agent_host().spawn_engine_coding_turn_as(
                    &core,
                    thread_id,
                    opening.prompt,
                    Some(opening.title),
                    crate::engine::thread_events::MessageOrigin::engine(opening.reason),
                    opening.implementer,
                    Box::new(move |reason| {
                        notifier.notify_main_check(MainCheckMsg::RepairOpenFailed {
                            thread_id,
                            reason: reason.to_string(),
                        })
                    }),
                );
            }),
            publish: Box::new(move |snapshot| {
                match publisher.state.main_check_snapshot.write() {
                    Ok(mut published) => *published = snapshot,
                    Err(poisoned) => *poisoned.into_inner() = snapshot,
                }
                let engine = publisher.clone();
                tokio::spawn(async move { engine.broadcast_changes_updated().await });
            }),
        };
        let mut driver = Driver::new(setup, hooks);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    msg = rx.recv() => match msg {
                        Some(msg) => driver.deliver(msg).await,
                        None => break,
                    },
                    _ = tokio::time::sleep(REPAIR_RETRY), if driver.repair_admits() => {
                        driver.deliver(MainCheckMsg::RefreshRepair).await;
                    }
                }
            }
            log_legacy!("[MainCheck] driver exiting, channel closed");
        });
        self.start_main_check_landing_feed();
        let engine = self.clone();
        let mut events = self.event_bus.subscribe();
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(frame) => {
                        let repair_owner = || engine.main_check_repair_owner();
                        if let Some(msg) = driver_wake_of(&frame.typed, &repair_owner) {
                            engine.notify_main_check(msg);
                        }
                    }
                    // INVARIANT: A dropped frame may have been a setting change or a repair
                    // archive, and re-reading either when nothing changed does nothing.
                    Err(RecvError::Lagged(_)) => {
                        engine.notify_main_check(MainCheckMsg::SettingChanged);
                        engine.notify_main_check(MainCheckMsg::RefreshRepair);
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    fn start_main_check_landing_feed(self: &Arc<Self>) {
        let (mut rx, mut replay) = LagReplay::subscribe(
            &self.event_bus,
            ReplayScope::Workspace,
            Some(LANDING_EVENT_TYPES.to_vec()),
        );
        let engine = self.clone();
        tokio::spawn(async move {
            while forward_landings(rx.recv().await, &mut replay, engine.pool(), |msg| {
                engine.notify_main_check(msg)
            })
            .await
            {}
        });
    }

    pub fn recover_main_check(&self) {
        self.notify_main_check(MainCheckMsg::Restore);
    }

    pub async fn stop_main_check(&self) {
        self.state.main_check_runner.stop().await;
    }
}

#[cfg(test)]
pub(crate) use crate::engine::restore_boot_settlement::settle_restored_checks;
#[cfg(test)]
use crate::engine::thread_events::main_check::SETTING_VALUES;

#[cfg(test)]
#[path = "integration_tests.rs"]
mod integration_tests;

#[cfg(test)]
mod setting_tests {
    use super::*;

    #[test]
    fn the_catalog_values_are_the_settings_wire_names() {
        let wire: Vec<String> = [
            MainCheckSetting::Here,
            MainCheckSetting::AnotherHost,
            MainCheckSetting::Off,
        ]
        .iter()
        .map(|setting| {
            serde_json::to_value(setting)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
        assert_eq!(wire, SETTING_VALUES);
        for value in SETTING_VALUES {
            let setting = MainCheckSetting::resolve(Some(value), false);
            assert_eq!(serde_json::to_value(setting).unwrap(), value);
        }
    }

    #[test]
    fn a_machine_made_workspace_never_checks_main() {
        for stored in [None, Some("here"), Some("off"), Some("bogus")] {
            for available in [true, false] {
                assert_eq!(
                    MainCheckSetting::effective(true, stored, available),
                    MainCheckSetting::AnotherHost
                );
                assert_eq!(
                    MainCheckSetting::effective(false, stored, available),
                    MainCheckSetting::resolve(stored, available)
                );
            }
        }
    }

    #[test]
    fn an_unset_or_unknown_value_defaults_by_availability() {
        for stored in [None, Some("bogus")] {
            assert_eq!(
                MainCheckSetting::resolve(stored, true),
                MainCheckSetting::Here
            );
            assert_eq!(
                MainCheckSetting::resolve(stored, false),
                MainCheckSetting::Off
            );
        }
    }
}

//! What starts and ends thread terminals from outside a request: the switch,
//! thread ends, the idle timer, engine teardown and boot recovery.

use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;

pub use super::sidecar::{
    bracketed_paste_change, remove_sidecar, sweep_orphaned_shells, switch_is_on, write_sidecar,
    DISABLED_REASON,
};
use super::TerminalRegistry;
use crate::engine::event_bus::{BusEvent, LagReplay, ReplayScope, SystemEvent};
use crate::engine::thread_events::{MessageOrigin, TerminalExitCause, ThreadEvent};
use crate::engine::LucidosEngine;

const TIMER: Duration = Duration::from_secs(60);
const ENDING_EVENT_TYPES: [&str; 4] = [
    "ThreadArchived",
    "ThreadDiscarded",
    "ThreadsDeleted",
    "PreferencesChanged",
];

/// Give every recorded `TerminalOpened` an exit. A restart ends every shell,
/// so an open with no exit reads as stopped by the engine.
pub async fn close_unmatched_opens(engine: &LucidosEngine) -> usize {
    let rows: Vec<(Uuid, String)> = match sqlx::query_as(
        "SELECT o.thread_id, o.payload->>'terminal_id' FROM events o \
         WHERE o.event_type = 'TerminalOpened' AND NOT EXISTS ( \
           SELECT 1 FROM events x WHERE x.event_type = 'TerminalExited' \
             AND x.thread_id = o.thread_id \
             AND x.payload->>'terminal_id' = o.payload->>'terminal_id')",
    )
    .fetch_all(engine.pool())
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            crate::log!(
                "[Terminal] could not read unmatched terminal opens: {}",
                lucidos_diagnostic_log::private(e.to_string())
            );
            return 0;
        }
    };
    let mut closed = 0;
    for (thread_id, terminal_id) in rows {
        let Ok(terminal_id) = terminal_id.parse() else {
            continue;
        };
        super::emit(
            &engine.event_bus,
            thread_id,
            ThreadEvent::TerminalExited {
                terminal_id,
                cause: TerminalExitCause::EngineStopped,
                exit_code: None,
                duration_secs: 0,
            },
            None,
        )
        .await;
        closed += 1;
    }
    closed
}

/// Boot recovery, run before the API is ready.
pub async fn recover_at_boot(engine: &LucidosEngine) {
    let workspace = engine.workspace_path().to_path_buf();
    let swept = match tokio::task::spawn_blocking(move || sweep_orphaned_shells(&workspace)).await {
        Ok(swept) => swept,
        Err(e) => {
            crate::log!(
                "[Terminal] the boot sweep of orphaned shells failed: {}",
                lucidos_diagnostic_log::private(e.to_string())
            );
            0
        }
    };
    let closed = close_unmatched_opens(engine).await;
    if swept + closed > 0 {
        crate::log!(
            "[Terminal] boot recovery swept {} shells and closed {} terminals",
            swept,
            closed
        );
    }
}

/// Start the subscriber that ends terminals when their thread ends or the
/// switch turns off, and the timer that enforces idle limits.
pub fn start(engine: &Arc<LucidosEngine>) {
    let (mut rx, mut replay) = LagReplay::subscribe(
        &engine.event_bus,
        ReplayScope::Workspace,
        Some(ENDING_EVENT_TYPES.to_vec()),
    );
    let subscriber = engine.clone();
    tokio::spawn(async move {
        while let Some(frames) = replay.read(rx.recv().await, subscriber.pool()).await {
            for frame in frames {
                react(&subscriber, &frame.typed).await;
            }
        }
    });
    let timer = engine.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(TIMER);
        loop {
            tick.tick().await;
            tick_once(&timer.terminals, timer.pool()).await;
        }
    });
}

/// One timer pass: end idle terminals, and end every terminal when a dropped
/// event left the switch off with shells still live.
pub async fn tick_once(terminals: &TerminalRegistry, pool: &sqlx::PgPool) {
    if terminals.live().await.is_empty() {
        return;
    }
    if !switch_is_on(pool).await {
        terminals.end_all(TerminalExitCause::Disabled).await;
        return;
    }
    terminals.reap_idle().await;
}

async fn react(engine: &LucidosEngine, event: &BusEvent) {
    match event {
        BusEvent::Thread {
            thread_id, event, ..
        } => {
            let cause = match event {
                ThreadEvent::ThreadArchived => TerminalExitCause::Archived,
                ThreadEvent::ThreadDiscarded { .. } => TerminalExitCause::Discarded,
                _ => return,
            };
            engine.terminals.end(*thread_id, cause).await;
        }
        BusEvent::System(SystemEvent::ThreadsDeleted { thread_ids, .. }) => {
            for thread_id in thread_ids {
                engine
                    .terminals
                    .end(*thread_id, TerminalExitCause::Deleted)
                    .await;
            }
        }
        BusEvent::System(SystemEvent::PreferencesChanged { key, actor, .. })
            if key == crate::core::prefs::TERMINAL_ENABLED.key() =>
        {
            if switch_is_on(engine.pool()).await {
                announce_turned_on(engine, actor.as_ref()).await;
            } else {
                engine.terminals.end_all(TerminalExitCause::Disabled).await;
            }
        }
        _ => {}
    }
}

/// Turning the terminal on is announced on every device (ADR 0356 decision 10).
async fn announce_turned_on(engine: &LucidosEngine, actor: Option<&MessageOrigin>) {
    let who = match actor {
        Some(MessageOrigin::Device { device_id }) => {
            crate::core::devices::DeviceStore::friendly_name(engine.pool(), device_id).await
        }
        _ => "this computer".to_owned(),
    };
    let message = format!(
        "Terminal turned on by {who}. Every paired device can now open a shell on this computer. \
         Turn it off in Settings → System → Developer."
    );
    if let Err(e) = engine
        .create_notification(
            "Terminal turned on",
            &message,
            None,
            None,
            None,
            Default::default(),
            actor.cloned(),
        )
        .await
    {
        crate::log!(
            "[Terminal] could not announce the switch: {}",
            lucidos_diagnostic_log::private(e.to_string())
        );
    }
}

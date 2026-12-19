use sqlx::PgPool;

use super::Reach;
use crate::llm::model_registry::ModelRegistry;
use lucidos_events::engine::event_bus::{BusEvent, EventEmitter, SystemEvent};
use lucidos_events::engine::thread_events::notification::{NavigateTarget, NavigateUi, Tap};

#[derive(sqlx::FromRow)]
struct Retirement {
    id: uuid::Uuid,
    retired: Option<String>,
    successor: String,
}

/// INVARIANT: Each `CommandJudgeRetired` event yields exactly one notification, across
/// restarts. The notification takes the event's id, and a recorded
/// `NotificationCreated` with that id marks the event as told.
/// Plan: `docs/plans/2026-12-18-command-judge-failures-never-break-work.md`, decision 14.
pub async fn notify_judge_retirements(
    pool: &PgPool,
    registry: &ModelRegistry,
    reach: &Reach,
    bus: &dyn EventEmitter,
) -> Result<(), sqlx::Error> {
    let untold: Vec<Retirement> = sqlx::query_as(
        "SELECT e.id, e.payload->'data'->>'retired' AS retired, \
                e.payload->'data'->>'successor' AS successor \
         FROM events e \
         WHERE e.event_type = 'CommandJudgeRetired' \
           AND NOT EXISTS (SELECT 1 FROM events n \
                           WHERE n.event_type = 'NotificationCreated' \
                             AND n.payload->'data'->>'id' = e.id::text) \
         ORDER BY e.sequence",
    )
    .fetch_all(pool)
    .await?;
    for retirement in untold {
        let provider = reach
            .route(registry, &retirement.successor)
            .map(|route| route.provider.label());
        bus.emit_or_log(
            BusEvent::System(retirement_notice(&retirement, provider)),
            "[AuxPurpose] judge-retired NotificationCreated",
        )
        .await;
    }
    Ok(())
}

fn retirement_notice(retirement: &Retirement, provider: Option<&str>) -> SystemEvent {
    let successor = match provider {
        Some(provider) => format!("{} ({provider})", retirement.successor),
        None => retirement.successor.clone(),
    };
    let message = match &retirement.retired {
        Some(retired) => {
            format!("{retired} was retired, so the command judge now uses {successor}.")
        }
        None => {
            format!("Its previous model was retired, so the command judge now uses {successor}.")
        }
    };
    SystemEvent::NotificationCreated {
        id: retirement.id.to_string(),
        title: format!("Command judge moved to {successor}"),
        message,
        task_id: None,
        app_id: None,
        thread_id: None,
        event_id: None,
        tap: Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::Settings,
                settings_view: Some("models".into()),
                fragment: Some("models:command-judge".into()),
                ..Default::default()
            }),
        },
        actor: None,
        audience: None,
        push_group: None,
    }
}

#[cfg(test)]
#[path = "judge_retired_tests.rs"]
mod tests;

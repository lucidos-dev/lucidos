//! What the user is told after Lucidos repaired a wiped workspace.

use chrono::{DateTime, Utc};
use tokio::sync::mpsc::UnboundedReceiver;
use uuid::Uuid;

use crate::core::history_copy::RepairReport;
use crate::engine::thread_events::notification::{NavigateTarget, NavigateUi, SettingsPage, Tap};
use crate::engine::SharedEngine;

const RESTORED: &str = "Workspace files restored";
const NOT_RESTORED: &str = "Workspace files could not be restored";

#[derive(Debug, PartialEq, Eq)]
struct Notice {
    title: &'static str,
    message: String,
    tap: Tap,
    thread: Option<Uuid>,
}

pub async fn announce_repairs(engine: SharedEngine, mut reports: UnboundedReceiver<RepairReport>) {
    while let Some(report) = reports.recv().await {
        if let Err(e) = announce(&engine, report).await {
            crate::log_legacy!("[HistoryCopy] could not tell the user about a repair: {e}");
        }
    }
}

pub async fn announce(
    engine: &SharedEngine,
    report: RepairReport,
) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>> {
    let thread = match report.thread {
        Some(id) => thread_title(engine.pool(), id).await?.map(|t| (id, t)),
        None => None,
    };
    let timezone = engine.user_timezone().await.parse().unwrap_or_default();
    let notice = notice(&report, thread, Utc::now(), timezone);
    engine
        .create_notification(
            notice.title,
            &notice.message,
            None,
            notice.thread,
            None,
            notice.tap,
            None,
        )
        .await
}

async fn thread_title(pool: &sqlx::PgPool, thread: Uuid) -> Result<Option<String>, sqlx::Error> {
    let title: Option<Option<String>> =
        sqlx::query_scalar("SELECT title FROM thread_summaries WHERE thread_id = $1")
            .bind(thread)
            .fetch_optional(pool)
            .await?;
    Ok(title.flatten().filter(|title| !title.trim().is_empty()))
}

fn notice(
    report: &RepairReport,
    thread: Option<(Uuid, String)>,
    now: DateTime<Utc>,
    timezone: chrono_tz::Tz,
) -> Notice {
    let repaired = match &report.result {
        Ok(repaired) => repaired,
        Err(reason) => {
            return Notice {
                title: NOT_RESTORED,
                message: format!(
                    "This workspace's files were deleted, and Lucidos could not put them back: \
                     {}. Open {} for the state of the copy.",
                    reason.trim_end_matches('.'),
                    SettingsPage::BACKUP.link()
                ),
                tap: SettingsPage::BACKUP.tap(),
                thread: None,
            }
        }
    };
    let (deleted, tap) = match &thread {
        Some((id, title)) => (
            format!("This workspace's files were deleted while “{title}” ran a command."),
            thread_tap(*id),
        ),
        None => (
            "This workspace's files were deleted.".to_string(),
            SettingsPage::BACKUP.tap(),
        ),
    };
    Notice {
        title: RESTORED,
        message: format!(
            "{deleted} Lucidos put back everything saved up to {}. Later edits may be missing.",
            clock(repaired.saved_until, now, timezone)
        ),
        tap,
        thread: thread.map(|(id, _)| id),
    }
}

fn thread_tap(thread: Uuid) -> Tap {
    Tap::Navigate {
        to: Box::new(NavigateUi {
            target: NavigateTarget::Thread,
            id: Some(thread.to_string()),
            ..Default::default()
        }),
    }
}

/// The time alone for today, and the date with it for an earlier day.
fn clock(at: DateTime<Utc>, now: DateTime<Utc>, timezone: chrono_tz::Tz) -> String {
    let at = at.with_timezone(&timezone);
    match at.date_naive() == now.with_timezone(&timezone).date_naive() {
        true => at.format("%H:%M").to_string(),
        false => at.format("%-d %B %H:%M").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::core::history_copy::Repaired;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 6, day, hour, 32, 0).unwrap()
    }

    fn repaired(thread: Option<Uuid>) -> RepairReport {
        RepairReport {
            thread,
            result: Ok(Repaired {
                saved_until: at(3, 12),
            }),
        }
    }

    const OSLO: chrono_tz::Tz = chrono_tz::Europe::Oslo;

    #[test]
    fn a_repair_names_the_thread_and_the_local_time_and_opens_the_thread() {
        let id = Uuid::new_v4();
        let thread = Some((id, "Clean up reports".to_string()));
        let notice = notice(&repaired(Some(id)), thread, at(3, 13), OSLO);
        assert_eq!(notice.title, "Workspace files restored");
        assert_eq!(
            notice.message,
            "This workspace's files were deleted while “Clean up reports” ran a command. \
             Lucidos put back everything saved up to 14:32. Later edits may be missing."
        );
        assert_eq!(notice.tap, thread_tap(id));
        assert_eq!(notice.thread, Some(id));
    }

    #[test]
    fn a_repair_without_a_known_thread_opens_the_backup_page() {
        let notice = notice(&repaired(None), None, at(4, 13), OSLO);
        assert_eq!(
            notice.message,
            "This workspace's files were deleted. Lucidos put back everything saved up to \
             3 June 14:32. Later edits may be missing."
        );
        assert_eq!(notice.tap, SettingsPage::BACKUP.tap());
        assert_eq!(notice.thread, None);
    }

    #[test]
    fn a_failed_repair_says_why_and_opens_the_backup_page() {
        let report = RepairReport {
            thread: Some(Uuid::new_v4()),
            result: Err("the disk is full".to_string()),
        };
        let notice = notice(&report, None, at(3, 13), OSLO);
        assert_eq!(notice.title, "Workspace files could not be restored");
        assert!(notice
            .message
            .contains("the disk is full. Open [Settings → System → Backup]"));
        assert_eq!(notice.tap, SettingsPage::BACKUP.tap());
    }
}

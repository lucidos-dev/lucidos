use uuid::Uuid;

use super::{LucidosEngine, ToolTextResult};

use crate::gateway_users::Reader;
use crate::llm::tool_names as tn;
use crate::scheduler::NotificationStore;

#[easy_ext::ext(NotificationsExt)]
pub(crate) impl LucidosEngine {
    async fn execute_notifications(&self, name: &str, args: &serde_json::Value) -> ToolTextResult {
        let default_action = if name == tn::READ_NOTIFICATIONS {
            "list"
        } else {
            ""
        };
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_action);

        match action {
            "list" => self.notifications_list(args).await,
            "mark_read" => self.notifications_mark_read(args).await,
            "mark_all_read" => self.notifications_mark_all_read().await,
            "" => Err(
                "Error: action is required (one of: list, mark_read, mark_all_read)".to_string(),
            ),
            other => Err(format!(
                "Error: unknown action '{}'. Use one of: list, mark_read, mark_all_read.",
                other
            )),
        }
    }

    async fn notifications_list(&self, args: &serde_json::Value) -> ToolTextResult {
        let filter = args
            .get("filter")
            .and_then(|v| v.as_str())
            .unwrap_or("unread");
        let limit = args
            .get("limit")
            .and_then(|v| v.as_i64())
            .unwrap_or(20)
            .clamp(1, 50);

        let notifications =
            match NotificationStore::get_filtered(&self.pool, &Reader::Team, filter, limit, None)
                .await
            {
                Ok(n) => n,
                Err(e) => return Err(format!("Error: failed to read notifications: {}", e)),
            };

        if notifications.is_empty() {
            return Ok(format!("No {} notifications.", filter));
        }

        let items: Vec<serde_json::Value> = notifications
            .iter()
            .map(|n| {
                serde_json::json!({
                    "id": n.id.to_string(),
                    "title": n.title,
                    "message": n.message,
                    "read": n.read,
                    "created_at": n.created_at.to_rfc3339(),
                    "task_id": n.task_id.map(|id| id.to_string()),
                })
            })
            .collect();

        serde_json::to_string_pretty(&items)
            .map_err(|e| format!("Error: failed to serialise notifications: {}", e))
    }

    async fn notifications_mark_read(&self, args: &serde_json::Value) -> ToolTextResult {
        let raw = args
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let id = match raw {
            Some(s) => match Uuid::parse_str(s) {
                Ok(id) => id,
                Err(_) => {
                    return Err(format!(
                    "Error: 'id' must be a notification UUID (from the 'list' action), got '{}'.",
                    s
                ))
                }
            },
            None => {
                return Err(
                    "Error: 'id' is required for mark_read (a notification UUID from 'list')."
                        .to_string(),
                )
            }
        };

        let marked = match NotificationStore::mark_read(
            &self.pool,
            &self.event_bus,
            &Reader::Team,
            id,
            None,
        )
        .await
        {
            Ok(b) => b,
            Err(e) => return Err(format!("Error: failed to mark notification read: {}", e)),
        };
        if !marked {
            return Ok(format!(
                "Notification {} was already read or does not exist.",
                id
            ));
        }
        Ok(format!(
            "[ACTION COMPLETED] Notification {} marked read.",
            id
        ))
    }

    async fn notifications_mark_all_read(&self) -> ToolTextResult {
        let count = match NotificationStore::mark_all_read(
            &self.pool,
            &self.event_bus,
            &Reader::Team,
            None,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                return Err(format!(
                    "Error: failed to mark all notifications read: {}",
                    e
                ))
            }
        };
        if count == 0 {
            return Ok("No unread notifications to mark read.".to_string());
        }
        Ok(format!(
            "[ACTION COMPLETED] Marked {} notification(s) read in the Notifications panel.",
            count
        ))
    }
}

#[cfg(test)]
pub(crate) fn recognized_actions() -> Vec<&'static str> {
    vec!["list", "mark_read", "mark_all_read"]
}

#[cfg(test)]
mod tests {
    use crate::capability_manifest::domain_for_tool;

    #[test]
    fn handler_actions_match_manifest() {
        let domain = domain_for_tool("notifications").expect("notifications domain");
        let mut manifest = domain.actions();
        manifest.sort();
        let mut handled = super::recognized_actions();
        handled.sort();
        assert_eq!(
            manifest, handled,
            "notifications handler actions drifted from the manifest \
             (capability_manifest::DOMAINS) — update both together"
        );
    }
}

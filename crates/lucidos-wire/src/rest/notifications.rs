//! Wire types for `/api/v1/notifications`, `/api/v1/notification*`, and
//! `/api/v1/push/*` endpoints.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Destination kind for a `navigate` notification tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationNavigateTarget {
    Files,
    Apps,
    AppStore,
    Plugins,
    Triggers,
    ThreadQueue,
    Changes,
    Notifications,
    Settings,
    App,
    File,
    Trigger,
    Thread,
    NewApp,
    NewTrigger,
    NewChat,
    Url,
}

/// UI destination payload for a `navigate` notification tap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationNavigateUi {
    pub target: NotificationNavigateTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_view: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_end: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

/// Action performed when a user taps a notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NotificationTap {
    Modal,
    Navigate {
        to: Box<NotificationNavigateUi>,
    },
    #[serde(rename = "restore-snapshot")]
    RestoreSnapshot {
        workspace_id: String,
        handle: String,
    },
    #[serde(rename = "undo-config-change")]
    UndoConfigChange {
        event_id: Uuid,
    },
    #[serde(rename = "judge-gate")]
    JudgeGate,
}

/// One notification item on the REST wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationWire {
    pub id: Uuid,
    pub task_id: Option<Uuid>,
    pub app_id: Option<String>,
    pub thread_id: Option<Uuid>,
    pub event_id: Option<Uuid>,
    pub title: String,
    pub message: String,
    pub read: bool,
    pub created_at: DateTime<Utc>,
    pub tap: NotificationTap,
}

/// Response body for `GET /api/v1/notifications` and
/// `GET /api/v1/notifications/before`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationsResponse {
    pub notifications: Vec<NotificationWire>,
    pub unread_count: i64,
    pub has_more: bool,
}

/// Response body for `POST /api/v1/notifications`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateNotificationResponse {
    pub success: bool,
    pub notification_id: Uuid,
}

/// Response body for `POST /api/v1/notification/native-receipt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeReceiptResponse {
    pub ok: bool,
}

/// Response body for `POST /api/v1/notification/read` and
/// `POST /api/v1/notifications/read-all`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkReadResponse {
    pub success: bool,
}

/// Response body for `GET /api/v1/push/vapid-key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VapidKeyResponse {
    pub public_key: String,
}

/// One push delivery log entry returned by `GET /api/v1/_test/push-log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushLogEntry {
    pub device_id: String,
    pub notification_id: Uuid,
    pub sent_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
}

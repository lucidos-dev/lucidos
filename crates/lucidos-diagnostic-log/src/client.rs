use crate::{line, private, Line, LogValue};
use serde::Deserialize;

/// INVARIANT: Max entries one batched `/api/v1/internal/client-logs` request may carry,
/// so a misbehaving client cannot flood a log in a single POST. The engine and
/// the gateway both enforce it, and codegen hands it to the frontend perf queue.
pub const CLIENT_LOG_MAX_BATCH: usize = 100;

pub const CLIENT_LOG_MAX_FIELD_LEN: usize = 256;
pub const CLIENT_LOG_MAX_DATA_LEN: usize = 4096;

#[derive(Debug, Deserialize)]
pub struct ClientLogRequest {
    pub category: String,
    #[serde(default)]
    pub code: Option<String>,
    pub message: String,
    #[serde(default)]
    pub data: serde_json::Value,
}

/// INVARIANT: Validates every entry before it builds any line, so a refused
/// batch writes nothing. `extra_categories` lets a caller share categories it
/// owns, such as a preference key this crate cannot name.
pub fn client_lines(
    entries: &[ClientLogRequest],
    user_agent: &str,
    extra_categories: &[&'static str],
) -> Result<Vec<Line>, &'static str> {
    if entries.len() > CLIENT_LOG_MAX_BATCH {
        return Err("too many entries");
    }
    let data = entries
        .iter()
        .map(serialized_data)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(entries
        .iter()
        .zip(data)
        .map(|(entry, data)| client_line(entry, &data, user_agent, extra_categories))
        .collect())
}

fn serialized_data(entry: &ClientLogRequest) -> Result<String, &'static str> {
    if entry.category.len() > CLIENT_LOG_MAX_FIELD_LEN
        || entry.message.len() > CLIENT_LOG_MAX_FIELD_LEN
        || entry
            .code
            .as_ref()
            .is_some_and(|code| code.len() > CLIENT_LOG_MAX_FIELD_LEN)
    {
        return Err("category/message too long");
    }
    let data = entry.data.to_string();
    if data.len() > CLIENT_LOG_MAX_DATA_LEN {
        return Err("data too large");
    }
    Ok(data)
}

/// INVARIANT: Only this closed vocabulary can cross the maintainer boundary. A client
/// cannot mark arbitrary strings shareable by choosing a JSON field name.
/// Unknown or older codes remain useful to the owner as private values.
enum ClientToken<'a> {
    Known(&'static str),
    Private(&'a str),
}

impl std::fmt::Display for ClientToken<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Known(value) => f.write_str(value),
            Self::Private(value) => f.write_str(value),
        }
    }
}

impl LogValue for ClientToken<'_> {
    fn is_private(&self) -> bool {
        matches!(self, Self::Private(_))
    }
}

fn client_token<'a>(value: &'a str, vocabularies: &[&[&'static str]]) -> ClientToken<'a> {
    vocabularies
        .iter()
        .flat_map(|vocabulary| vocabulary.iter().copied())
        .find(|known| *known == value)
        .map(ClientToken::Known)
        .unwrap_or(ClientToken::Private(value))
}

const CLIENT_CATEGORIES: &[&str] = &[
    "sw",
    "perf",
    "error",
    "lifecycle",
    "deeplink",
    "nav",
    "widget",
    "chunk",
    "device-database",
    "scroll",
    "restore-admission",
    "event-stream",
    "native-tap",
    "devices",
    "mobile",
    "page-health",
    "safe-area",
    "seen-target",
    "ipc",
    "connection",
    "chat",
    "toast-press",
    "render",
    "shell-scroll",
    "composer-press",
    "follow",
    "composer-typing",
    "app-link",
    "app-fullscreen",
    "storage-pressure",
];

const CLIENT_CODES: &[&str] = &[
    "quota",
    "uncaught",
    "unhandledrejection",
    "startup",
    "dispatch",
    "probe",
    "load_failed",
    "prefetch_failed",
    "fetch_path_slow",
    "fetch_path_wedged",
    "released_on_hide",
    "open_blocked",
    "restore",
    "failed",
    "stalled",
    "admitted_after_stall",
    "drain",
    "hand_over_failed",
    "cleared_ghost_focus",
    "focus-reveal",
    "sample",
    "stall",
    "invoke-failed",
    "invoke-recovered",
    "state_changed",
    "send_retried",
    "thread_render_probe",
    "rebuild_corrupted_thread",
    "snap-back",
    "short",
    "outcome",
    "reading",
    "settled",
    "missed-frame",
    "asset_failed",
    "push",
    "notificationclick",
    "fouc",
    "pageshow",
    "route_thread_hash_landed",
    "route_thread_hash_not_found",
    "route_thread_hash_failed",
    "route_notifications_hash",
    "route_thread_hash",
    "handle_hash_location",
    "external-url-blocked",
    "external-url-opened-on-retry",
    "link-click-after-swipe",
    "thread-load",
    "thread-backfill",
    "main-thread-stall",
    "interaction",
    "loaf",
    "longtask",
    "perf-probe-support",
    "boot",
    "navigation",
    "group",
    "thread-render",
    "thread-rerender",
    "open",
    "answer",
];

fn client_line(
    entry: &ClientLogRequest,
    data: &str,
    user_agent: &str,
    extra_categories: &[&'static str],
) -> Line {
    line!(
        "[Client/{}] {} {} code={} ua={}",
        client_token(&entry.category, &[CLIENT_CATEGORIES, extra_categories]),
        private(&entry.message),
        private(data),
        client_token(entry.code.as_deref().unwrap_or(""), &[CLIENT_CODES]),
        private(user_agent)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Destination;

    fn entry(category: &str, message: &str, data: serde_json::Value) -> ClientLogRequest {
        ClientLogRequest {
            category: category.into(),
            code: None,
            message: message.into(),
            data,
        }
    }

    fn only_line(entry: ClientLogRequest, user_agent: &str, extra: &[&'static str]) -> Line {
        client_lines(&[entry], user_agent, extra)
            .unwrap()
            .pop()
            .unwrap()
    }

    #[test]
    fn client_lines_keep_codes_but_never_share_message_data_or_user_agent() {
        let mut e = entry(
            "error",
            "PRIVATE_CLIENT_MESSAGE",
            serde_json::json!({ "url": "PRIVATE_CLIENT_DATA", "status": 500 }),
        );
        e.code = Some("uncaught".into());
        let line = only_line(e, "PRIVATE_USER_AGENT", &[]);
        let maintainer = line.render(Destination::Maintainer);
        assert!(maintainer.contains("[Client/error]"));
        assert!(maintainer.contains("code=uncaught"));
        assert!(!maintainer.contains("PRIVATE_"), "{maintainer}");
        let owner = line.render(Destination::Owner);
        for marker in [
            "PRIVATE_CLIENT_MESSAGE",
            "PRIVATE_CLIENT_DATA",
            "PRIVATE_USER_AGENT",
        ] {
            assert!(owner.contains(marker));
        }
    }

    #[test]
    fn client_supplied_classifications_cannot_make_arbitrary_text_shareable() {
        let mut e = entry(
            "PRIVATE_CATEGORY",
            "PRIVATE_MESSAGE",
            serde_json::Value::Null,
        );
        e.code = Some("PRIVATE_CODE".into());
        let line = only_line(e, "", &[]);
        assert!(!line.render(Destination::Maintainer).contains("PRIVATE_"));
        assert!(line.render(Destination::Owner).contains("PRIVATE_CODE"));
    }

    #[test]
    fn only_the_caller_extra_categories_widen_the_vocabulary() {
        let shared = only_line(
            entry("caller-owned", "m", serde_json::Value::Null),
            "",
            &["caller-owned"],
        );
        assert!(shared
            .render(Destination::Maintainer)
            .contains("[Client/caller-owned]"));
        let private = only_line(entry("caller-owned", "m", serde_json::Value::Null), "", &[]);
        assert!(!private
            .render(Destination::Maintainer)
            .contains("caller-owned"));
    }

    #[test]
    fn a_refused_entry_refuses_the_whole_batch() {
        let ok = || entry("perf", "open", serde_json::json!({ "openMs": 1234 }));
        assert_eq!(client_lines(&[ok(), ok()], "", &[]).unwrap().len(), 2);
        let mut long_code = ok();
        long_code.code = Some("x".repeat(CLIENT_LOG_MAX_FIELD_LEN + 1));
        assert!(client_lines(&[ok(), long_code], "", &[]).is_err());
        let long = "x".repeat(CLIENT_LOG_MAX_FIELD_LEN + 1);
        let long_category = entry(&long, "m", serde_json::Value::Null);
        assert_eq!(
            client_lines(&[long_category], "", &[]).err(),
            Some("category/message too long")
        );
        let big = entry(
            "perf",
            "open",
            serde_json::json!("x".repeat(CLIENT_LOG_MAX_DATA_LEN)),
        );
        assert!(client_lines(&[big], "", &[]).is_err());
        let too_many: Vec<_> = (0..=CLIENT_LOG_MAX_BATCH).map(|_| ok()).collect();
        assert!(client_lines(&too_many, "", &[]).is_err());
    }
}

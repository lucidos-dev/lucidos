use crate::core::devices::SeenDevice;
use crate::core::{prefs, DeviceStore, EventRow, EventStore, PreferenceStore};
use sqlx::PgPool;
use std::collections::HashMap;
use uuid::Uuid;

const SAFE_PREFERENCE_KEYS: &[&str] = &[
    prefs::TIMEZONE.key(),
    prefs::LANGUAGE.key(),
    prefs::THEME_MODE.key(),
    prefs::THEME.key(),
    prefs::FONT_FAMILY.key(),
    prefs::UI_SCALE.key(),
    prefs::MOTION.key(),
    "text-size",
    "font-size",
    prefs::PUSH_NOTIFICATIONS.key(),
    prefs::CHAT_MODEL.key(),
    prefs::TRIGGER_MODEL.key(),
    prefs::CHAT_REASONING_EFFORTS.key(),
    prefs::IMAGE_MODEL.key(),
];

const COMPACT_PREFERENCE_KEYS: &[&str] = &[
    prefs::TIMEZONE.key(),
    prefs::LANGUAGE.key(),
    prefs::THEME_MODE.key(),
    prefs::UI_SCALE.key(),
    prefs::TERMINAL_ENABLED.key(),
];

const DEVICE_LABEL_PREFIX: &str = "- label: ";
const DEVICE_DETAILS_PREFIX: &str = "- details: ";
const CONTEXT_HEADER: &str = "[USER DEVICE & PREFERENCES]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceContextFormat {
    Full,
    Compact,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DeviceContext {
    #[doc(hidden)]
    pub device_lines: Vec<String>,
    #[doc(hidden)]
    pub known_devices: Vec<SeenDevice>,
    #[doc(hidden)]
    pub preference_lines: Vec<String>,
    #[doc(hidden)]
    pub has_device_id: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextFingerprint(DeviceContextFormat, String);

impl DeviceContext {
    pub fn render(&self) -> String {
        if self.device_lines.is_empty()
            && self.known_devices.is_empty()
            && self.preference_lines.is_empty()
        {
            return String::new();
        }

        let mut out = format!("{CONTEXT_HEADER}\n");
        if !self.device_lines.is_empty() {
            out.push_str("Last used device (when this context was built):\n");
            out.push_str(&self.device_lines.join("\n"));
            out.push('\n');
        } else {
            out.push_str("Last used device: unavailable for this turn.\n");
        }
        if !self.known_devices.is_empty() {
            let known_device_lines: Vec<String> =
                self.known_devices.iter().map(format_known_device).collect();
            out.push_str("Known devices, most recently seen first:\n");
            out.push_str(&known_device_lines.join("\n"));
            out.push('\n');
        }

        if !self.preference_lines.is_empty() {
            if self.has_device_id {
                out.push_str(
                    "Effective preferences for this device (global plus device-specific overrides):\n",
                );
            } else {
                out.push_str("Global user-facing preferences:\n");
            }
            out.push_str(&self.preference_lines.join("\n"));
            out.push('\n');
        }

        out.push_str(
            "Use these facts when interpreting user-facing UI/UX requests. \
             Apps should respect the theme mode, theme, font, UI scale and motion (key animations on \
             `data-motion`). Style with the theme variables, never hardcoded colours, so \
             the theme applies. Use rem/em-sized layout where user scale should apply.\n",
        );
        out.push_str("[END USER DEVICE & PREFERENCES]");
        out
    }

    fn render_compact(&self) -> Option<String> {
        let label = self.device_fact(DEVICE_LABEL_PREFIX);
        let preferences: Vec<String> = self
            .preference_lines
            .iter()
            .filter_map(|line| line.strip_prefix("- ")?.split_once(": "))
            .filter(|(key, _)| COMPACT_PREFERENCE_KEYS.contains(key))
            .map(|(key, value)| format!("{key}={}", one_line(value)))
            .collect();
        if label.is_none() && preferences.is_empty() {
            return None;
        }

        let mut device = label.map_or_else(|| "unavailable".to_string(), one_line);
        // DeviceStore formats tooltip details as "<browser or app> on <OS>".
        if let Some((_, os)) = self
            .device_fact(DEVICE_DETAILS_PREFIX)
            .and_then(|details| details.rsplit_once(" on "))
        {
            device.push_str(&format!(" ({})", one_line(os)));
        }
        let preferences = if preferences.is_empty() {
            "unavailable".to_string()
        } else {
            preferences.join("; ")
        };
        Some(format!(
            "{CONTEXT_HEADER} Device: {device}\nPreferences: {preferences}"
        ))
    }

    fn device_fact(&self, prefix: &str) -> Option<&str> {
        self.device_lines
            .iter()
            .find_map(|line| line.strip_prefix(prefix))
    }

    #[doc(hidden)]
    pub fn fingerprint(&self) -> ContextFingerprint {
        let mut known: Vec<(&str, &str, Option<&str>)> = self
            .known_devices
            .iter()
            .map(|d| (d.id.as_str(), d.label.as_str(), d.details.as_deref()))
            .collect();
        known.sort();
        let facts = (
            &self.device_lines,
            self.has_device_id,
            &self.preference_lines,
            known,
        );
        ContextFingerprint(
            DeviceContextFormat::Full,
            serde_json::to_string(&facts).expect("strings and booleans always serialize"),
        )
    }
}

fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub struct DeviceBlock {
    pub text: String,
    pub fingerprint: ContextFingerprint,
}

struct SentDeviceContext {
    conversation: String,
    fingerprint: ContextFingerprint,
}

#[derive(Default)]
pub struct SentDeviceContexts(std::sync::Mutex<HashMap<Uuid, SentDeviceContext>>);

impl SentDeviceContexts {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, SentDeviceContext>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn block_for(
        &self,
        thread_id: Uuid,
        conversation: Option<&str>,
        unread: &[ContextFingerprint],
        context: &DeviceContext,
    ) -> Option<DeviceBlock> {
        self.block_for_format(
            thread_id,
            conversation,
            unread,
            context,
            DeviceContextFormat::Full,
        )
    }

    pub fn block_for_format(
        &self,
        thread_id: Uuid,
        conversation: Option<&str>,
        unread: &[ContextFingerprint],
        context: &DeviceContext,
        format: DeviceContextFormat,
    ) -> Option<DeviceBlock> {
        let (text, fingerprint) = match format {
            DeviceContextFormat::Full => {
                let text = context.render();
                if text.is_empty() {
                    return None;
                }
                (text, context.fingerprint())
            }
            DeviceContextFormat::Compact => {
                let text = context.render_compact()?;
                let fingerprint = ContextFingerprint(format, text.clone());
                (text, fingerprint)
            }
        };
        let held = self.entries().get(&thread_id).is_some_and(|sent| {
            Some(sent.conversation.as_str()) == conversation && sent.fingerprint == fingerprint
        }) && unread.iter().all(|queued| *queued == fingerprint);
        (!held).then_some(DeviceBlock { text, fingerprint })
    }

    /// INVARIANT: Call once the agent has read an input carrying the block.
    pub fn record(&self, thread_id: Uuid, conversation: &str, fingerprint: ContextFingerprint) {
        self.entries().insert(
            thread_id,
            SentDeviceContext {
                conversation: conversation.to_string(),
                fingerprint,
            },
        );
    }

    /// INVARIANT: Compaction can drop the block from the agent's summary.
    pub fn forget(&self, thread_id: Uuid) {
        self.entries().remove(&thread_id);
    }
}

/// INVARIANT: Build the user environment block shared by the chat agent and coding-agent
/// sessions, for an already resolved device. It is intentionally compact and
/// allowlisted: `preferences` also stores the engine's own bookkeeping. Callers go through [`build_user_device_preferences_context_for_turn`].
#[doc(hidden)]
pub async fn build_user_device_preferences_context(
    pool: &PgPool,
    device_id: Option<&str>,
) -> DeviceContext {
    DeviceContext {
        device_lines: build_device_lines(pool, device_id).await,
        known_devices: build_known_devices(pool).await,
        preference_lines: build_preference_lines(pool, device_id).await,
        has_device_id: device_id.is_some(),
    }
}

const USER_ACTION_EVENT_TYPES: &[&str] =
    &["MessageReceived", "PromptInjected", "UserQuestionAnswered"];

/// INVARIANT: The *last used device*: the device of the user's newest action in the
/// current turn, from `turn_anchor` (the event that started it) on.
///
/// A question answered from the laptop after the turn started on the phone
/// makes the laptop the last used device. Nothing before the anchor counts.
/// With no anchor, or a failed lookup, the turn's own device stands.
/// `navigate_ui` and the context block both read it here, so they agree.
///
/// A hand-over may have replaced the id the event recorded. The answer is then
/// the id the device answers to now, so a navigation reaches the open page.
pub async fn last_used_device(
    pool: &PgPool,
    thread_id: Uuid,
    turn_anchor: Option<Uuid>,
    turn_device: Option<&str>,
) -> Option<String> {
    let recorded = recorded_last_used_device(pool, thread_id, turn_anchor, turn_device).await?;
    match DeviceStore::current_id(pool, &recorded).await {
        Ok(Some(current)) => Some(current),
        Ok(None) => Some(recorded),
        Err(e) => {
            log_legacy!("[AgentContext] current id lookup failed for device {recorded}: {e}");
            Some(recorded)
        }
    }
}

async fn recorded_last_used_device(
    pool: &PgPool,
    thread_id: Uuid,
    turn_anchor: Option<Uuid>,
    turn_device: Option<&str>,
) -> Option<String> {
    let fallback = turn_device.map(str::to_string);
    let Some(anchor) = turn_anchor else {
        return fallback;
    };
    let newest = sqlx::query_scalar::<_, String>(
        "SELECT device FROM ( \
             SELECT sequence, COALESCE( \
                 CASE WHEN payload->'actor'->>'kind' = 'device' \
                      THEN payload->'actor'->>'device_id' END, \
                 CASE WHEN payload->'origin'->>'kind' = 'device' \
                      THEN payload->'origin'->>'device_id' END, \
                 NULLIF(payload->>'device_id', '')) AS device \
             FROM events \
             WHERE thread_id = $1 \
               AND event_type = ANY($3) \
               AND sequence >= (SELECT sequence FROM events WHERE id = $2 AND thread_id = $1) \
         ) turn WHERE device IS NOT NULL \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .bind(anchor)
    .bind(USER_ACTION_EVENT_TYPES)
    .fetch_optional(pool)
    .await;
    match newest {
        Ok(found) => found.or(fallback),
        Err(e) => {
            log_legacy!(
                "[AgentContext] last used device lookup failed for thread {thread_id}: {e}"
            );
            fallback
        }
    }
}

pub async fn build_user_device_preferences_context_for_turn(
    pool: &PgPool,
    thread_id: Uuid,
    turn_anchor: Option<Uuid>,
    turn_device: Option<&str>,
) -> DeviceContext {
    let device = last_used_device(pool, thread_id, turn_anchor, turn_device).await;
    build_user_device_preferences_context(pool, device.as_deref()).await
}

const KNOWN_DEVICES_LIMIT: i64 = 5;
const KNOWN_DEVICES_WITHIN_DAYS: i32 = 30;

pub async fn build_user_device_preferences_context_for_origin(
    pool: &PgPool,
    event_store: &EventStore,
    thread_id: Uuid,
    origin_id: Uuid,
) -> DeviceContext {
    let device_id = match event_store.get_event_by_id(origin_id).await {
        Ok(Some(row)) => device_from_event_row(&row),
        Ok(None) => None,
        Err(e) => {
            log_legacy!(
                "[AgentContext] Failed to load origin event {} for device/preferences context: {}",
                origin_id,
                e
            );
            None
        }
    };
    build_user_device_preferences_context_for_turn(
        pool,
        thread_id,
        Some(origin_id),
        device_id.as_deref(),
    )
    .await
}

pub fn prepend_user_device_preferences_context(context: &str, text: &str) -> String {
    if context.trim().is_empty() {
        return text.to_string();
    }
    if text.trim().is_empty() {
        return context.to_string();
    }
    format!("{context}\n\n{text}")
}

#[doc(hidden)]
pub fn device_from_event_row(row: &EventRow) -> Option<String> {
    if row.event_type != "MessageReceived" && row.event_type != "PromptInjected" {
        return None;
    }
    row.payload
        .get("device_id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| {
            row.payload
                .get("origin")
                .and_then(|origin| origin.get("device_id"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
}

#[doc(hidden)]
pub async fn build_device_lines(pool: &PgPool, device_id: Option<&str>) -> Vec<String> {
    let Some(device_id) = device_id else {
        return Vec::new();
    };
    let raw = match DeviceStore::tooltip_info(pool, device_id).await {
        Some(tooltip) => tooltip,
        None => DeviceStore::friendly_name(pool, device_id).await,
    };
    let (label, details) = split_device_label_details(&raw);
    let mut lines = vec![
        format!("- id: {device_id}"),
        format!("{DEVICE_LABEL_PREFIX}{label}"),
    ];
    if let Some(details) = details {
        lines.push(format!("{DEVICE_DETAILS_PREFIX}{details}"));
    }
    lines
}

async fn build_known_devices(pool: &PgPool) -> Vec<SeenDevice> {
    match DeviceStore::recently_seen(pool, KNOWN_DEVICES_LIMIT, KNOWN_DEVICES_WITHIN_DAYS).await {
        Ok(devices) => devices,
        Err(e) => {
            log_legacy!(
                "[AgentContext] Failed to list known devices for agent context: {}",
                e
            );
            Vec::new()
        }
    }
}

#[doc(hidden)]
pub fn format_known_device(device: &SeenDevice) -> String {
    let mut facts: Vec<String> = device.details.iter().cloned().collect();
    facts.push(format!("seen {}", format_age(device.seen_secs_ago)));
    if device.visible_now {
        facts.push("Lucidos visible now".to_string());
    }
    format!(
        "- {} (id {}): {}",
        device.label,
        device.id,
        facts.join("; ")
    )
}

pub fn format_age(secs: i64) -> String {
    match secs {
        s if s < 60 => "just now".to_string(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s if s < 2 * 86_400 => "1 day ago".to_string(),
        s => format!("{} days ago", s / 86_400),
    }
}

#[doc(hidden)]
pub fn split_device_label_details(raw: &str) -> (String, Option<String>) {
    let mut lines = raw.lines().map(str::trim).filter(|line| !line.is_empty());
    let label = lines.next().unwrap_or("unknown").to_string();
    let details = lines.collect::<Vec<_>>().join("; ");
    let details = if details.is_empty() {
        None
    } else {
        Some(details)
    };
    (label, details)
}

async fn build_preference_lines(pool: &PgPool, device_id: Option<&str>) -> Vec<String> {
    let prefs = match device_id {
        Some(id) => PreferenceStore::get_all_for_device(pool, id).await,
        None => PreferenceStore::get_all(pool).await,
    };
    let prefs = match prefs {
        Ok(prefs) => prefs,
        Err(e) => {
            log_legacy!(
                "[AgentContext] Failed to load user-facing preferences for agent context: {}",
                e
            );
            HashMap::new()
        }
    };

    format_preference_lines(&prefs)
}

#[doc(hidden)]
pub fn terminal_preference_line(values: &HashMap<String, String>) -> String {
    let pref = prefs::TERMINAL_ENABLED;
    let enabled = pref.resolve(values.get(pref.key()).map(String::as_str));
    format!("- {}: {enabled}", pref.key())
}

#[doc(hidden)]
pub fn format_preference_lines(prefs: &HashMap<String, String>) -> Vec<String> {
    SAFE_PREFERENCE_KEYS
        .iter()
        .filter_map(|key| {
            prefs
                .get(*key)
                .filter(|value| !value.trim().is_empty())
                .map(|value| format!("- {key}: {value}"))
        })
        .chain(std::iter::once(terminal_preference_line(prefs)))
        .collect()
}

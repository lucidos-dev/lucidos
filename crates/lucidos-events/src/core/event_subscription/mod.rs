pub mod condition;
pub mod limits;

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::thread_events::ThreadEvent;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventSubscription {
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<Value>,
}

impl EventSubscription {
    pub fn event_type_candidates(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.event_type.as_str())
            .chain(root_thread_alias(&self.event_type))
            .chain(factory_main_check_event(&self.event_type))
    }

    pub fn matches_type(&self, event_type: &str) -> bool {
        self.event_type_candidates().any(|name| name == event_type)
    }

    /// INVARIANT: Whether this subscription matches an incoming event.
    ///
    /// **The single predicate both dispatch paths run.** The trigger matcher
    /// and event-wait dispatcher must agree on every `(subscription, event)`
    /// pair. Neither may re-implement name matching or call
    /// [`condition::evaluate`] directly. Callers must apply `is_subscribable`
    /// upstream first. That gate depends on the event alone, so fan-out runs
    /// it once instead of per subscription.
    pub fn matches(&self, event_type: &str, payload: &Value) -> bool {
        self.matches_type(event_type) && condition::evaluate(self.condition.as_ref(), payload)
    }

    pub fn any_matches(subs: &[EventSubscription], event_type: &str, payload: &Value) -> bool {
        subs.iter().any(|sub| sub.matches(event_type, payload))
    }

    pub fn normalize_list(
        subs: impl IntoIterator<Item = EventSubscription>,
    ) -> Vec<EventSubscription> {
        subs.into_iter()
            .filter_map(|sub| {
                let trimmed = sub.event_type.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(EventSubscription {
                        event_type: trimmed.to_string(),
                        condition: sub.condition,
                    })
                }
            })
            .collect()
    }

    pub fn from_object_entry(obj: &serde_json::Map<String, Value>) -> Option<Self> {
        let event_type = obj.get("event_type")?.as_str()?.trim();
        if event_type.is_empty() {
            return None;
        }
        let condition = obj.get("condition").filter(|v| !v.is_null()).cloned();
        Some(EventSubscription {
            event_type: event_type.to_string(),
            condition,
        })
    }
}

pub static ROOT_THREAD_ROLE_ALIASES: LazyLock<Vec<(&str, &str)>> = LazyLock::new(|| {
    ThreadEvent::LEGACY_TYPE_NAME_ALIASES
        .iter()
        .filter_map(|&legacy| {
            let suffix = legacy.strip_prefix("WorkItem")?;
            let current = ThreadEvent::RESERVED_TYPE_NAMES
                .iter()
                .copied()
                .find(|name| name.strip_prefix("RootThread") == Some(suffix))?;
            Some((legacy, current))
        })
        .collect()
});

pub fn root_thread_alias(event_type: &str) -> Option<&'static str> {
    ROOT_THREAD_ROLE_ALIASES
        .iter()
        .find_map(|&(old, new)| match event_type {
            name if name == old => Some(new),
            name if name == new => Some(old),
            _ => None,
        })
}

fn factory_main_check_event(event_type: &str) -> Option<&'static str> {
    match event_type {
        "MainCheckFailed" => Some("FactoryMainCheckFailed"),
        "MainCheckPassed" => Some("FactoryMainCheckPassed"),
        "MainCheckRedClosed" => Some("FactoryMainCheckRedClosed"),
        _ => None,
    }
}

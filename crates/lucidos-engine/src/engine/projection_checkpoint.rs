use std::sync::Mutex;

use crate::core::store::EventHistoryStamp;
use lucidos_secret_store::{SealingContext, SecretKey};

#[derive(Default)]
pub struct ProjectionCheckpoints(Mutex<Option<(EventHistoryStamp, SecretKey)>>);

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    Seal,
    Open,
}

struct TriggerScope<'a>(&'a str);

impl SealingContext for TriggerScope<'_> {
    fn name(&self) -> String {
        format!("event-projection:{}", self.0)
    }

    fn empty_means_none(&self) -> bool {
        false
    }
}

impl ProjectionCheckpoints {
    pub fn transform(
        &self,
        stamp: EventHistoryStamp,
        trigger: &str,
        operation: Operation,
        text: &str,
    ) -> Option<String> {
        let scope = TriggerScope(trigger);
        let mut guard = self.0.lock().ok()?;
        if guard.as_ref().is_some_and(|(current, _)| *current != stamp) {
            *guard = None;
        }
        match operation {
            Operation::Seal => {
                let (_, key) = guard.get_or_insert_with(|| (stamp, SecretKey::generate()));
                key.seal(&scope, text).ok()
            }
            Operation::Open => {
                let (_, key) = guard.as_ref()?;
                key.open(&scope, text).ok()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_checkpoint_keys_are_ephemeral_and_bound_to_trigger_and_generation() {
        let stamp = EventHistoryStamp {
            generation: 1,
            restore_id: None,
            restore_boundary_sequence: None,
        };
        let cache = ProjectionCheckpoints::default();
        let text = "projection fixture";
        let sealed = cache
            .transform(stamp.clone(), "example-trigger", Operation::Seal, text)
            .unwrap();
        assert!(!sealed.contains(text));
        assert_eq!(
            cache.transform(stamp.clone(), "example-trigger", Operation::Open, &sealed),
            Some(text.to_owned())
        );
        assert!(cache
            .transform(stamp.clone(), "another-trigger", Operation::Open, &sealed)
            .is_none());
        assert!(ProjectionCheckpoints::default()
            .transform(stamp.clone(), "example-trigger", Operation::Open, &sealed)
            .is_none());
        let advanced = EventHistoryStamp {
            generation: 2,
            ..stamp
        };
        assert!(cache
            .transform(advanced, "example-trigger", Operation::Open, &sealed)
            .is_none());
    }
}

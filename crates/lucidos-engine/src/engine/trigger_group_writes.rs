//! Facade over `lucidos_core::ports::scheduler::trigger_group_writes` plus the
//! `LucidosEngine` serialized trigger-group helpers.

pub use lucidos_core::ports::scheduler::trigger_group_writes::*;

use crate::engine::thread_events::MessageOrigin;
use crate::engine::LucidosEngine;

impl LucidosEngine {
    pub async fn create_trigger_group_serialized(
        &self,
        raw_name: &str,
        explicit_order: Option<i32>,
        actor: Option<MessageOrigin>,
    ) -> Result<CreatedTriggerGroup, CreateTriggerGroupError> {
        create_trigger_group_locked(
            &self.trigger_groups,
            &self.event_bus,
            &self.trigger_group_write_lock,
            raw_name,
            explicit_order,
            actor,
        )
        .await
    }

    pub async fn rename_trigger_group_serialized(
        &self,
        group_id: &str,
        raw_new_name: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), RenameTriggerGroupError> {
        rename_trigger_group_locked(
            &self.trigger_groups,
            &self.event_bus,
            &self.trigger_group_write_lock,
            group_id,
            raw_new_name,
            actor,
        )
        .await
    }
}

//! Facade over `lucidos_core::ports::scheduler::trigger_writes` plus the
//! `TriggerPermissionBridge` implementation on `LucidosEngine`.

use std::path::Path;

use serde_json::Value;
use uuid::Uuid;

pub use lucidos_core::ports::scheduler::trigger_writes::*;
pub use lucidos_core::ports::scheduler::TriggerPermissionBridge;

use crate::engine::permission::menu;
use crate::engine::thread_events::permission::request::RequestOption;
use crate::engine::thread_events::permission::Action;
use crate::engine::thread_events::MessageOrigin;
use crate::engine::LucidosEngine;

impl TriggerPermissionBridge for LucidosEngine {
    fn one_line(&self, title: &str) -> String {
        crate::engine::permission::one_line(title)
    }

    fn menu_options(&self, action: Action, asker: Uuid, declined: &str) -> Vec<RequestOption> {
        menu::options(action, asker, declined)
    }

    fn allow_once_label(&self) -> &'static str {
        menu::ALLOW_ONCE_LABEL
    }

    fn always_allow_label(&self) -> &'static str {
        menu::ALWAYS_ALLOW_LABEL
    }

    fn dont_allow_label(&self) -> &'static str {
        menu::DONT_ALLOW_LABEL
    }

    fn always_deny_label(&self) -> &'static str {
        menu::ALWAYS_DENY_LABEL
    }

    fn grants_nothing_by_name(&self, program: &str) -> bool {
        if let Some(service) = self.guard_service() {
            return service.grants_nothing_by_name(program);
        }
        let head = program
            .trim_start_matches('\\')
            .rsplit('/')
            .next()
            .unwrap_or(program);
        lucidos_core::ports::guard::GRANTS_NOTHING_HEADS.contains(&head)
    }

    fn extract_unsettled_trigger_program_pattern(
        &self,
        tool: &str,
        args: &Value,
        workspace_path: &Path,
    ) -> Option<String> {
        self.guard_service()?
            .extract_unsettled_trigger_program_pattern(tool, args, workspace_path)
    }
}

impl LucidosEngine {
    pub fn permission_bridge(&self) -> &dyn TriggerPermissionBridge {
        self
    }

    pub fn trigger_registry_writer(&self) -> TriggerRegistryWriter<'_> {
        TriggerRegistryWriter {
            event_bus: &self.event_bus,
            trigger_configs: &self.trigger_configs,
            workspace_path: &self.workspace_path,
            write_lock: &self.trigger_write_lock,
        }
    }

    pub async fn emit_trigger_write(
        &self,
        write: TriggerWrite,
        trigger_id: &str,
        payload: Value,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.trigger_registry_writer()
            .write(write, trigger_id, payload, actor)
            .await
    }

    pub async fn emit_trigger_write_or_log(
        &self,
        write: TriggerWrite,
        trigger_id: &str,
        payload: Value,
        actor: Option<MessageOrigin>,
        module: &str,
    ) {
        self.trigger_registry_writer()
            .write_or_log(write, trigger_id, payload, actor, module)
            .await;
    }
}

//! Thin facade over `ToolRegistryPort` while Wave D completes Rounds 2 and 3.
//!
//! Kept as a single file (not `engine/tools/mod.rs`) so `source_scan::engine_source("engine/tools/...")`
//! resolves straight to `crates/lucidos-tools/src/engine/tools/...`.

use std::sync::Arc;

use crate::engine::ports::tools::ToolRegistryPort;
use crate::engine::LucidosEngine;

fn tool_registry(engine: &LucidosEngine) -> &Arc<dyn ToolRegistryPort> {
    engine.tool_registry_port().expect(
        "ToolRegistryPort is not registered on LucidosEngine; call tools_wiring::register(&engine)",
    )
}

pub(crate) mod app_capture {
    use std::time::Duration;
    use uuid::Uuid;

    use crate::core::ArtifactManager;
    use crate::engine::event_bus::EventBus;
    use crate::engine::pending_answers::PendingCaptures;
    use crate::engine::LucidosEngine;

    pub(crate) use crate::engine::ports::tools::CAPTURE_TIMEOUT;

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn app_ui_tool_impl(
        engine: &LucidosEngine,
        bus: &EventBus,
        pool: &sqlx::PgPool,
        pending: &PendingCaptures,
        artifacts: &ArtifactManager,
        args: &serde_json::Value,
        thread_id: Uuid,
        refresh: bool,
        last_used: Option<&str>,
        timeout: Duration,
    ) -> Result<String, String> {
        super::tool_registry(engine)
            .app_ui_tool_impl(
                bus, pool, pending, artifacts, args, thread_id, refresh, last_used, timeout,
            )
            .await
    }
}

pub(crate) mod email {
    use crate::core::email::mail_command::MailSendDraft;
    use crate::core::email::mailbox::MailboxRequest;
    use crate::engine::thread_events::MessageOrigin;
    use crate::engine::LucidosEngine;

    type BoxError = Box<dyn std::error::Error + Send + Sync>;

    #[easy_ext::ext(EmailExt)]
    pub(crate) impl LucidosEngine {
        async fn execute_mailbox(
            &self,
            request: MailboxRequest,
            actor: MessageOrigin,
        ) -> Result<serde_json::Value, BoxError> {
            super::tool_registry(self)
                .execute_mailbox(self, request, actor)
                .await
        }

        async fn prepare_mail_draft(
            &self,
            draft: &MailSendDraft,
        ) -> Result<serde_json::Value, BoxError> {
            super::tool_registry(self)
                .prepare_mail_draft(self, draft)
                .await
        }
    }
}

pub(crate) mod files {
    use crate::engine::LucidosEngine;

    pub(crate) use crate::engine::ports::tools::{EditFileArgs, FileEditResult, WriteAuthorship};

    #[easy_ext::ext(DataFileEditExt)]
    pub(crate) impl LucidosEngine {
        async fn edit_file_at_path(
            &self,
            args: EditFileArgs<'_>,
        ) -> Result<FileEditResult, String> {
            super::tool_registry(self)
                .edit_file_at_path(self, args)
                .await
        }
    }
}

pub(crate) mod import {
    use std::path::Path;

    use crate::engine::event_bus::ArtifactWriter;
    use crate::engine::LucidosEngine;

    type BoxError = Box<dyn std::error::Error + Send + Sync>;

    #[easy_ext::ext(ImportExt)]
    pub(crate) impl LucidosEngine {
        async fn import_file_from_path(
            &self,
            source: &Path,
            dest_relative: &str,
            writer: ArtifactWriter,
        ) -> Result<(String, String, String), BoxError> {
            super::tool_registry(self)
                .import_file_from_path(self, source, dest_relative, writer)
                .await
        }
    }
}

pub(crate) mod memory {
    use crate::engine::thread_events::MessageOrigin;
    use crate::engine::LucidosEngine;
    use crate::memory::CorrectionReply;

    type BoxError = Box<dyn std::error::Error + Send + Sync>;

    #[easy_ext::ext(MemoryExt)]
    pub(crate) impl LucidosEngine {
        async fn correct_memory_by_id(
            &self,
            args: &serde_json::Value,
            actor: Option<MessageOrigin>,
        ) -> Result<CorrectionReply, BoxError> {
            super::tool_registry(self)
                .correct_memory_by_id(self, args, actor)
                .await
        }
    }
}

pub(crate) mod plugins {
    use std::collections::BTreeMap;
    use std::path::Path;

    use crate::core::plugin_marketplaces::InstalledPluginSummary;
    use crate::engine::thread_events::MessageOrigin;
    use crate::engine::LucidosEngine;

    type BoxError = Box<dyn std::error::Error + Send + Sync>;

    pub(crate) use crate::engine::ports::tools::{
        ConfirmedInstall, ConfirmedUninstall, LocalChangeReport, PluginOwner, ProposedUpstream,
        PLUGIN_INSTALL_REQUEST_PREFIX, PLUGIN_UNINSTALL_REQUEST_PREFIX,
    };

    pub(crate) mod hooks {
        pub(crate) use crate::engine::ports::tools::PLUGIN_HOOKS_CONFIRMATION_REQUIRED as CONFIRMATION_REQUIRED;
    }

    pub(crate) mod marketplaces {
        use crate::engine::thread_events::MessageOrigin;
        use crate::engine::LucidosEngine;

        pub(crate) use crate::engine::ports::tools::{
            MarketplaceRegistration, MarketplaceRemoval, MarketplaceWriteError,
        };

        #[easy_ext::ext(MarketplacesExt)]
        pub(crate) impl LucidosEngine {
            async fn register_plugin_marketplace(
                &self,
                source: &str,
                name: Option<&str>,
                actor: Option<MessageOrigin>,
            ) -> Result<MarketplaceRegistration, MarketplaceWriteError> {
                super::super::tool_registry(self)
                    .register_plugin_marketplace(self, source, name, actor)
                    .await
            }

            async fn unregister_plugin_marketplace(
                &self,
                id: &str,
                actor: Option<MessageOrigin>,
            ) -> Result<Option<MarketplaceRemoval>, String> {
                super::super::tool_registry(self)
                    .unregister_plugin_marketplace(self, id, actor)
                    .await
            }
        }
    }

    pub(crate) async fn installed_plugin_summaries(
        engine: &LucidosEngine,
        pool: &sqlx::PgPool,
        workspace_path: &Path,
    ) -> Result<Vec<InstalledPluginSummary>, BoxError> {
        super::tool_registry(engine)
            .installed_plugin_summaries(pool, workspace_path)
            .await
    }

    pub(crate) async fn find_plugin_owning_app(
        engine: &LucidosEngine,
        app_id: &str,
    ) -> Result<Option<PluginOwner>, BoxError> {
        super::tool_registry(engine)
            .find_plugin_owning_app(&engine.pool, app_id)
            .await
    }

    pub(crate) async fn event_hook_plugin_ids(
        engine: &LucidosEngine,
    ) -> Result<BTreeMap<String, String>, BoxError> {
        super::tool_registry(engine)
            .event_hook_plugin_ids(&engine.pool)
            .await
    }

    pub(crate) fn sweep_expired_stagings(engine: &LucidosEngine) -> Vec<String> {
        super::tool_registry(engine)
            .sweep_expired_stagings(&engine.pending_installs, &engine.pending_uninstalls)
    }

    pub(crate) async fn stage_install_request(
        engine: &LucidosEngine,
        source_str: &str,
    ) -> Result<String, String> {
        super::tool_registry(engine)
            .stage_install_request(engine, source_str)
            .await
    }

    pub(crate) async fn stage_uninstall_request(
        engine: &LucidosEngine,
        id: &str,
    ) -> Result<String, String> {
        super::tool_registry(engine)
            .stage_uninstall_request(engine, id)
            .await
    }

    pub(crate) async fn confirm_pending_install(
        engine: &LucidosEngine,
        install_id: &str,
        keep_local_changes: bool,
        owner_confirmed_hooks: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<ConfirmedInstall, String> {
        super::tool_registry(engine)
            .confirm_pending_install(
                engine,
                install_id,
                keep_local_changes,
                owner_confirmed_hooks,
                actor,
            )
            .await
    }

    pub(crate) async fn confirm_pending_uninstall(
        engine: &LucidosEngine,
        uninstall_id: &str,
        owner_confirmed_hooks: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<ConfirmedUninstall, String> {
        super::tool_registry(engine)
            .confirm_pending_uninstall(engine, uninstall_id, owner_confirmed_hooks, actor)
            .await
    }

    pub(crate) async fn cancel_pending_install(
        engine: &LucidosEngine,
        install_id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        super::tool_registry(engine)
            .cancel_pending_install(engine, install_id, actor)
            .await
    }

    pub(crate) async fn cancel_pending_uninstall(
        engine: &LucidosEngine,
        uninstall_id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String> {
        super::tool_registry(engine)
            .cancel_pending_uninstall(engine, uninstall_id, actor)
            .await
    }

    pub(crate) async fn propose_local_patch_upstream(
        engine: &LucidosEngine,
        query: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<ProposedUpstream, String> {
        super::tool_registry(engine)
            .propose_local_patch_upstream(engine, query, actor)
            .await
    }
}

pub(crate) mod recall {
    use uuid::Uuid;

    use crate::engine::ports::tools::FindHit;
    use crate::engine::summary_tree::recall::SearchHit;
    use crate::engine::summary_tree::view::NodeId;
    use crate::engine::LucidosEngine;

    type BoxError = Box<dyn std::error::Error + Send + Sync>;

    #[easy_ext::ext(RecallExt)]
    pub(crate) impl LucidosEngine {
        async fn recall_zoom(
            &self,
            id: NodeId,
            levels: u32,
        ) -> Result<serde_json::Value, BoxError> {
            super::tool_registry(self)
                .recall_zoom(self, id, levels)
                .await
        }

        async fn recall_date(&self, id: NodeId) -> Result<serde_json::Value, BoxError> {
            super::tool_registry(self).recall_date(self, id).await
        }

        async fn recall_search(
            &self,
            text: &str,
            limit: usize,
        ) -> Result<Vec<SearchHit>, BoxError> {
            super::tool_registry(self)
                .recall_search(self, text, limit)
                .await
        }

        async fn recall_find(
            &self,
            query: &str,
            limit: usize,
            cost_thread: Option<Uuid>,
        ) -> Result<Vec<FindHit>, BoxError> {
            super::tool_registry(self)
                .recall_find(self, query, limit, cost_thread)
                .await
        }
    }
}

pub(crate) mod scheduler {
    pub(crate) use crate::engine::ports::tools::validate_trigger_run;
    #[cfg(test)]
    pub(crate) use crate::engine::ports::tools::{parse_run_arg, validate_script_path};
}

pub(crate) mod widgets {
    use uuid::Uuid;

    use crate::engine::thread_events::MessageOrigin;
    use crate::engine::LucidosEngine;

    #[easy_ext::ext(WidgetFitExt)]
    pub(crate) impl LucidosEngine {
        async fn check_widget_fit(
            &self,
            app_id: &str,
            thread_id: Uuid,
            preferred: Option<&str>,
        ) -> String {
            super::tool_registry(self)
                .check_widget_fit(self, app_id, thread_id, preferred)
                .await
        }

        async fn check_widget_fit_with_renderer(
            &self,
            app_id: &str,
            thread_id: Uuid,
            handle: &str,
            device: &str,
            actor: MessageOrigin,
        ) -> String {
            super::tool_registry(self)
                .check_widget_fit_with_renderer(self, app_id, thread_id, handle, device, actor)
                .await
        }
    }
}

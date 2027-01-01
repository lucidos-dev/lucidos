#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_core;

pub use lucidos_core::{
    log, log_legacy, log_line, log_stamp, module_label, providers_settings, restore_floor_sql,
    typed_log_line,
};

pub mod api_shared;
pub mod app_reach_policy;
pub use lucidos_core::boot_failure;
pub use lucidos_core::boot_report;
pub use lucidos_core::capability_manifest;
#[doc(hidden)]
pub mod codegen_inputs;
pub mod core {
    pub use lucidos_content::core::*;
    pub use lucidos_content::core::{
        base_path, credentials, data_prefixes, secret_store, technical_literacy,
    };
    pub use lucidos_core::core::*;
    pub use lucidos_snapshot::core::*;

    pub mod workspace_relocation {
        pub use lucidos_core::core::workspace_relocation::*;

        /// INVARIANT: The engine owns the workspace and has not started work when this runs.
        pub async fn at_boot(
            bus: &crate::engine::event_bus::EventBus,
            workspace: &std::path::Path,
        ) -> Result<Option<AppliedRelocation>, Box<dyn std::error::Error + Send + Sync>> {
            let Some(relocation) =
                lucidos_home::workspace_relocation::WorkspaceRelocation::load(workspace)?
            else {
                return Ok(None);
            };
            if let Some(sequence) = applied_sequence(bus.pool(), &relocation).await? {
                return Ok(Some(AppliedRelocation::from_applied(relocation, sequence)));
            }
            lucidos_content::core::repositories::RepositoryStore::relocate_workspace_paths(
                bus,
                &relocation,
            )
            .await?;
            Ok(Some(commit_boot_relocation(bus, relocation).await?))
        }
    }
}
pub mod core_backup_oauth;
pub use lucidos_core::diagnostic_bundles;
pub use lucidos_core::diagnostic_log;
pub mod engine;
pub use lucidos_core::engine::{proxy_auth_layer, proxy_token_cache};
pub use lucidos_core::engine_runtime;
#[cfg(any(test, feature = "test-support"))]
mod engine_test_support;
pub use lucidos_core::gateway_auth;
pub use lucidos_core::gateway_devices;
pub use lucidos_core::gateway_users;
#[cfg(test)]
mod guard_tests;
pub use lucidos_core::internal_faults;
pub mod llm {
    pub use lucidos_llm::llm::*;
}
pub use {async_compression, tokio_util};
pub mod mcp {
    pub use lucidos_core::ports::guard::{
        describe_dropped_mcp_tools, dropped_notice, mcp_tool_char_ceiling,
        mcp_tool_char_ceiling_for, parse_mcp_tool_name, McpBudget, McpContentPart, McpCostTotals,
        McpDroppedTools, McpManagerHandle, McpServerStatus, McpStartFailure, McpStartOutcome,
        McpStopOutcome, McpToolOutput, McpToolStatus, McpToolSurface, McpToolsSource,
        NoopMcpManager, CALLABLE_NOW,
    };
}
pub mod memory {
    pub use lucidos_core::ports::memory::{
        cosine_similarity, model_id_from_env, CorrectedMemory, CorrectionRefusal, CorrectionReply,
        EmbedderSlot, EmbeddingModelLoadState, EmbeddingModelStatus, EmbeddingProvider,
        ExtractedFact, ImportanceDistribution, MemoryEntry, MemoryIndexHandle, MemorySource,
        MemoryStats, QueryClassification, SearchResult, SimilarEntry, TopicCount,
        DEFAULT_EMBEDDING_MODEL, EMBEDDER_UNAVAILABLE, EXTRACTOR_VERSION, MEMORY_CORRECTED,
        MEMORY_CORRECTION_THRESHOLD, MODEL_BGE_SMALL_EN, MODEL_MULTILINGUAL_E5_SMALL,
        RETRIEVAL_MIN_IMPORTANCE, RETRIEVAL_MIN_SIMILARITY,
    };
}
pub use lucidos_core::net_config;
pub use lucidos_core::paths;
pub mod runtime;
pub mod scheduler;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support {
    pub mod context_ceiling_fixture;
    pub use crate::engine_test_support::{
        boot_mock_engine, boot_mock_engine_with_context, boot_mock_engine_with_drivers,
        boot_mock_engine_with_host, spawn_self_signed_ok_upstream, test_coding_agent_registry,
    };
    pub use lucidos_content::test_support::{
        seed_oauth_account, seed_oauth_account_with_desired, seed_oauth_connection,
    };
    pub use lucidos_core::test_support::*;

    pub async fn setup_test_db() -> (sqlx::PgPool, String) {
        crate::core::secret_store::key_store::install_test_key_store();
        lucidos_core::test_support::setup_test_db().await
    }
}
pub mod triggers;

pub use engine::LucidosEngine;

pub struct BuildIdentity {
    pub id: &'static str,
    pub release: &'static str,
    pub release_dirty: bool,
    pub engine_version: &'static str,
}

static BUILD_IDENTITY: std::sync::OnceLock<BuildIdentity> = std::sync::OnceLock::new();

impl BuildIdentity {
    pub fn install(self) {
        assert!(
            BUILD_IDENTITY.set(self).is_ok(),
            "engine build identity already installed"
        );
    }
}

const UNSTAMPED_BUILD: BuildIdentity = BuildIdentity {
    id: "",
    release: "",
    release_dirty: false,
    engine_version: "",
};

pub fn build_identity() -> &'static BuildIdentity {
    if let Some(identity) = BUILD_IDENTITY.get() {
        return identity;
    }
    // INVARIANT: Release-dependent unit tests get the repository RELEASE, compiled into
    // the test build only, so the shipped library stays unstamped.
    #[cfg(test)]
    {
        static TEST_BUILD: BuildIdentity = BuildIdentity {
            release: include_str!("../../../RELEASE").trim_ascii_end(),
            ..UNSTAMPED_BUILD
        };
        &TEST_BUILD
    }
    #[cfg(not(test))]
    &UNSTAMPED_BUILD
}

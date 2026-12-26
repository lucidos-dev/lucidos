//! Thin facade over `ChatPort` for `lucidos-api` handlers.

use std::sync::Arc;

use crate::engine::ports::chat::ChatPort;
use crate::engine::LucidosEngine;

pub(super) fn chat_port(engine: &LucidosEngine) -> &Arc<dyn ChatPort> {
    engine.chat_port().expect(
        "ChatPort is not registered on LucidosEngine; call lucidos_chat::service::ChatServiceImpl::register(&engine)",
    )
}

pub mod process {
    pub mod footprint_sections {
        use crate::engine::prompt_footprint::WorkspacePromptFootprint;
        use crate::engine::LucidosEngine;

        #[easy_ext::ext(FootprintSectionsExt)]
        pub(crate) impl LucidosEngine {
            async fn workspace_prompt_footprint(
                &self,
            ) -> Result<WorkspacePromptFootprint, Box<dyn std::error::Error + Send + Sync>>
            {
                super::super::chat_port(self)
                    .workspace_prompt_footprint(self)
                    .await
            }
        }
    }
}

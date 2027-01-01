#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_core;

pub use lucidos_core::{log_legacy, module_label, paths, providers_settings};
pub use lucidos_engine::core;

pub mod engine;
pub mod llm;
#[cfg(test)]
mod runtime {
    mod plan_ladder_tests;
}
#[cfg(test)]
mod test_support;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod gateway_test_support {
    pub use crate::llm::claude_gateway::{
        account::ClaudeGatewayAccountStore,
        mock_gateway::{ManualClock, MockGateway, ScriptedResolver},
        tokens::{RefreshLock, StoredGatewayAccess},
        GrantedTokens,
    };
}

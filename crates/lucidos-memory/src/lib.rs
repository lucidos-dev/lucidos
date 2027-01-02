#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_core;

pub use async_trait::async_trait;
#[cfg(any(test, feature = "test-support"))]
pub use lucidos_core::test_support;
pub mod core {
    pub use lucidos_content::core::*;
    pub use lucidos_content::core::{
        base_path, credentials, data_prefixes, secret_store, technical_literacy,
    };
    pub use lucidos_core::core::*;
}
pub use lucidos_core::{
    log, log_legacy, log_line, log_stamp, module_label, paths, ports, runtime, typed_log_line,
};
pub use lucidos_llm::llm;

pub mod engine;
pub mod memory;
pub mod service;

#[cfg(test)]
pub(crate) mod test_util {
    #[cfg(feature = "real-embedder-tests")]
    enum SharedEmbedder {
        Ready(crate::memory::FastEmbedProvider),
        FetchUnavailable(String),
    }

    #[cfg(feature = "real-embedder-tests")]
    use crate::memory::fastembed::is_model_fetch_failure;

    #[cfg(feature = "real-embedder-tests")]
    pub fn shared_embedder() -> Option<&'static crate::memory::FastEmbedProvider> {
        use crate::memory::FastEmbedProvider;
        use std::sync::OnceLock;
        static PROVIDER: OnceLock<SharedEmbedder> = OnceLock::new();
        let outcome = PROVIDER.get_or_init(|| match FastEmbedProvider::new() {
            Ok(provider) => SharedEmbedder::Ready(provider),
            Err(e) if is_model_fetch_failure(e.as_ref()) => {
                SharedEmbedder::FetchUnavailable(e.to_string())
            }
            Err(e) => panic!("FastEmbedProvider init failed (not a model-fetch error): {e}"),
        });
        match outcome {
            SharedEmbedder::Ready(provider) => Some(provider),
            SharedEmbedder::FetchUnavailable(msg) => {
                crate::log_legacy!(
                    "[real-embedder-tests] SKIP: MultilingualE5Small model unavailable \
                     (huggingface.co fetch failed): {msg}"
                );
                None
            }
        }
    }
}

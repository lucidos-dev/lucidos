pub use lucidos_engine::api_shared::*;

pub mod proxy;
pub(crate) mod proxy_builtin;
pub(crate) mod proxy_cost;
pub(crate) mod proxy_hmac_layer;
pub mod proxy_migration;
pub(crate) mod proxy_oauth_layer;
pub(crate) mod proxy_pipeline;
pub(crate) mod proxy_pipeline_builder;
pub(crate) mod proxy_pipeline_config;
pub(crate) mod proxy_redaction;
pub(crate) mod proxy_script_layer;
pub(crate) mod proxy_script_runner;
pub(crate) mod proxy_speech;
pub(crate) mod proxy_static_layers;
pub(crate) mod proxy_timeout;
pub(crate) mod proxy_url;

#[doc(hidden)]
pub mod wasm_test_internals {
    pub use crate::api::proxy_pipeline_builder::{build_pipeline, PipelineBuildContext};
    pub use crate::api::proxy_pipeline_config::{
        CredentialHandleConfig, LayerConfig, PipelineConfig, StaticKind,
    };
}

pub use proxy::{load_proxy_config, router, InsecureTransport, ProxyConfigLoad, RejectedProvider};

use axum::{
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};

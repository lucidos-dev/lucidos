//! `ProxyPort` implementation backed by `lucidos-api-proxy`.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;

use lucidos_engine::api_shared::ModelProxyInfo;
use lucidos_engine::engine::ports::proxy::{BuiltinProxyState, CostOwner, ProxyPort};
use lucidos_engine::engine::LucidosEngine;

use crate::api::{proxy, proxy_builtin};

pub struct ApiProxyPort;

#[async_trait]
impl ProxyPort for ApiProxyPort {
    fn handshake_script_paths(&self, workspace_path: &Path) -> Vec<String> {
        proxy::load_proxy_config(workspace_path).handshake_script_paths()
    }

    async fn reload_proxy_modules(
        &self,
        engine: &LucidosEngine,
        workspace_path: &Path,
    ) -> Result<Vec<String>, String> {
        proxy::reload_proxy_modules_into(engine, workspace_path).await
    }

    fn builtin_proxy_name_for_service(&self, service_name: &str) -> Option<&'static str> {
        proxy_builtin::builtin_proxy_for_service(service_name).map(|p| p.name)
    }

    async fn builtin_proxy_state_by_name(
        &self,
        engine: &Arc<LucidosEngine>,
        proxy_name: &str,
    ) -> BuiltinProxyState {
        let Some(proxy) = proxy_builtin::BUILTIN_PROXIES
            .iter()
            .find(|p| p.name == proxy_name)
        else {
            return BuiltinProxyState::Unknown;
        };
        proxy_builtin::builtin_proxy_state(engine, proxy).await
    }

    async fn render_builtin_proxies_block(&self, engine: &Arc<LucidosEngine>) -> String {
        proxy_builtin::render_builtin_proxies_block(
            &proxy_builtin::builtin_proxy_states(engine).await,
        )
    }

    fn model_proxy_info(&self, provider: &str, wire_id: &str) -> Option<ModelProxyInfo> {
        proxy_builtin::model_proxy_info(provider, wire_id)
    }

    async fn dispatch_named_proxy(
        &self,
        engine: &Arc<LucidosEngine>,
        workspace_path: &Path,
        name: &str,
        method: Method,
        path: String,
        query: Option<String>,
        headers: HeaderMap,
        body: Bytes,
        cost_owner: CostOwner,
    ) -> Result<Response, (StatusCode, String)> {
        let resolved = proxy::resolve_named_proxy(engine, workspace_path, name).await?;
        proxy::dispatch_resolved(
            engine,
            name,
            resolved,
            method,
            path,
            query,
            headers,
            body,
            cost_owner,
            &proxy::Attempt::Retrying,
        )
        .await
    }
}

use crate::engine::ports::proxy::{BuiltinProxyState, CostOwner, ProxyPort};
use crate::engine::LucidosEngine;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Answers every dispatch with 200 and keeps what it was asked to send.
#[derive(Default)]
pub(super) struct RecordingProxyPort {
    pub sent: Mutex<Vec<(HeaderMap, Bytes)>>,
}

#[async_trait::async_trait]
impl ProxyPort for RecordingProxyPort {
    fn handshake_script_paths(&self, _workspace_path: &Path) -> Vec<String> {
        Vec::new()
    }

    async fn reload_proxy_modules(
        &self,
        _engine: &LucidosEngine,
        _workspace_path: &Path,
    ) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn builtin_proxy_name_for_service(&self, _service_name: &str) -> Option<&'static str> {
        None
    }

    async fn builtin_proxy_state_by_name(
        &self,
        _engine: &Arc<LucidosEngine>,
        _proxy_name: &str,
    ) -> BuiltinProxyState {
        BuiltinProxyState::NotConfigured
    }

    async fn render_builtin_proxies_block(&self, _engine: &Arc<LucidosEngine>) -> String {
        String::new()
    }

    fn model_proxy_info(
        &self,
        _provider: &str,
        _wire_id: &str,
    ) -> Option<crate::api_shared::ModelProxyInfo> {
        None
    }

    async fn dispatch_named_proxy(
        &self,
        _engine: &Arc<LucidosEngine>,
        _workspace_path: &Path,
        _name: &str,
        _method: Method,
        _path: String,
        _query: Option<String>,
        headers: HeaderMap,
        body: Bytes,
        _cost_owner: CostOwner,
    ) -> Result<Response, (StatusCode, String)> {
        self.sent.lock().unwrap().push((headers, body));
        Ok("ok".into_response())
    }
}

/// Request arguments both request tools must send, with the body each one
/// puts on the wire.
pub(super) fn sent_bodies() -> Vec<(serde_json::Value, &'static str)> {
    use serde_json::json;
    vec![
        (json!({"body": {"a": [1, "x"]}}), r#"{"a":[1,"x"]}"#),
        (json!({"body": [1, 2]}), "[1,2]"),
        (json!({"body": 42}), "42"),
        (json!({"body": false}), "false"),
        (json!({"body": " {\"a\": 1}\n"}), " {\"a\": 1}\n"),
        (json!({"body": null}), ""),
        (json!({"headers": null}), ""),
        (json!({}), ""),
    ]
}

/// Headers both request tools must refuse, with the text the refusal names.
pub(super) fn refused_headers() -> Vec<(serde_json::Value, &'static str)> {
    use serde_json::json;
    vec![
        (json!({"X-Limit": 5}), "X-Limit"),
        (json!({"bad name": "v"}), "bad name"),
        (json!({"X-Split": "a\nb"}), "X-Split"),
        (json!("X-Text: v"), "headers"),
        (json!(["X-List"]), "headers"),
    ]
}

//! INVARIANT: `proxy_request` + `reload_proxy_modules` LLM tools.
//!
//! `proxy_request` calls a backend through the engine proxy: an entry in
//! `data/config/apis.json`, or a builtin provider proxy. It resolves names
//! exactly as `lucidos proxy` does. The credential value never reaches the
//! model; only the proxy *name* does.
//!
//! `reload_proxy_modules` re-scans `data/auth-modules/` and atomically
//! swaps the engine's compiled-module map. Same code path as the HTTP
//! `POST /api/v1/proxy-modules/reload` endpoint and as the post-install
//! reload triggered by `install_plugin` when the plugin ships
//! `auth-modules/` content.

use super::super::LucidosEngine;
use super::http::{render_http_body, request_body, request_headers};
use crate::engine::ports::proxy::{request_path_has_traversal, CostOwner};
use crate::engine::ports::tools::ToolExecutionOutcome;
use crate::engine::thread_events::http_tool_failure;
use axum::http::{Method, StatusCode};
use axum::response::Response;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn proxy_result(response: Result<Response, (StatusCode, String)>) -> ToolExecutionOutcome {
    let response = match response {
        Ok(response) => response,
        Err((status, message)) => {
            let trimmed = message.trim();
            if trimmed.is_empty() {
                let summary = http_tool_failure(status.as_u16());
                return ToolExecutionOutcome::error_with_summary(
                    format!("Error: {summary}"),
                    summary,
                );
            }
            return ToolExecutionOutcome::error_with_summary(
                format!("Error: {trimmed}"),
                trimmed.to_owned(),
            );
        }
    };
    let status = response.status();
    let bytes = match axum::body::to_bytes(response.into_body(), 100 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return if status.is_success() {
                ToolExecutionOutcome::error("Error: Failed to read proxy response body")
            } else {
                let summary = http_tool_failure(status.as_u16());
                ToolExecutionOutcome::error_with_summary(format!("Error: {summary}"), summary)
            };
        }
    };
    if !status.is_success() {
        let code = status.as_u16();
        let summary = http_tool_failure(code);
        let snippet: String = String::from_utf8_lossy(&bytes).chars().take(500).collect();
        let text = if snippet.is_empty() {
            format!("Error: {summary}")
        } else {
            format!("HTTP Error {code}: {snippet}")
        };
        return ToolExecutionOutcome::error_with_summary(text, summary);
    }
    ToolExecutionOutcome::success_data(render_http_body(&bytes))
}

#[easy_ext::ext(ProxyExt)]
pub(crate) impl LucidosEngine {
    async fn execute_proxy_tool(
        &self,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
    ) -> ToolExecutionOutcome {
        let name = match args.get("name").and_then(|v| v.as_str()) {
            Some(n) if !n.is_empty() => n,
            _ => return ToolExecutionOutcome::error("Error: 'name' is required"),
        };
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if request_path_has_traversal(path) {
            return ToolExecutionOutcome::error(
                "Error: path may not contain '..' or backslash segments",
            );
        }
        let method_str = args.get("method").and_then(|v| v.as_str()).unwrap_or("GET");
        let body = request_body(args).unwrap_or_default();
        let headers = match request_headers(args) {
            Ok(headers) => headers,
            Err(refusal) => return ToolExecutionOutcome::error(format!("Error: {refusal}")),
        };

        let method = match Method::from_bytes(method_str.to_uppercase().as_bytes()) {
            Ok(method) => method,
            Err(_) => {
                return ToolExecutionOutcome::error(format!(
                    "Error: Invalid HTTP method '{method_str}'"
                ))
            }
        };
        let Some(proxy_port) = self.proxy_port() else {
            return ToolExecutionOutcome::error("Error: Proxy port not registered");
        };
        let engine_arc = self.clone_arc();

        log_legacy!("[Proxy LLM] {} {}", method.as_str(), name);
        let response = proxy_port
            .dispatch_named_proxy(
                &engine_arc,
                &self.workspace_path,
                name,
                method,
                path.to_string(),
                None,
                headers,
                body,
                CostOwner {
                    thread: Some(thread_id),
                    trigger: crate::scheduler::user_tasks::current_trigger_id(),
                },
            )
            .await;
        proxy_result(response).await
    }

    async fn execute_reload_proxy_modules_tool(&self) -> Result<String, BoxError> {
        let proxy_port = self.proxy_port().ok_or("Proxy port not registered")?;
        let names = proxy_port
            .reload_proxy_modules(self, &self.workspace_path)
            .await
            .map_err(|e| format!("WASM module reload failed: {e}"))?;
        Ok(serde_json::json!({"loaded": names}).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

    #[tokio::test]
    async fn proxy_errors_keep_dispatch_diagnostics_and_sanitize_upstream_summaries() {
        use crate::engine::thread_events::ToolResultOutcome;

        let upstream = proxy_result(Ok(
            (StatusCode::TOO_MANY_REQUESTS, "private body").into_response()
        ))
        .await;
        assert_eq!(
            upstream.into_parts(),
            (
                ToolResultOutcome::Error,
                "HTTP Error 429: private body".into(),
                Some("Rate-limited (HTTP 429)".into()),
            )
        );

        let local = proxy_result(Err((
            StatusCode::BAD_GATEWAY,
            "proxy 'stripe' is not configured".into(),
        )))
        .await;
        assert_eq!(
            local.into_parts(),
            (
                ToolResultOutcome::Error,
                "Error: proxy 'stripe' is not configured".into(),
                Some("proxy 'stripe' is not configured".into()),
            )
        );
    }

    #[tokio::test]
    async fn a_proxy_request_sends_its_whole_body_and_refuses_a_bad_header() {
        use super::super::proxy_port_fixture::{refused_headers, sent_bodies, RecordingProxyPort};
        use crate::engine::thread_events::ToolResultOutcome;
        use crate::test_support::{boot_mock_engine, setup_test_db, teardown_test_db};

        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let port = std::sync::Arc::new(RecordingProxyPort::default());
        engine.register_proxy_port(port.clone());

        for (mut args, body) in sent_bodies() {
            args["name"] = "example".into();
            args["method"] = "POST".into();
            let (outcome, text, _) = engine
                .execute_proxy_tool(&args, uuid::Uuid::new_v4())
                .await
                .into_parts();
            assert_eq!(outcome, ToolResultOutcome::Success, "{args}: {text}");
            let (headers, sent) = port.sent.lock().unwrap().pop().expect("one dispatch");
            assert_eq!(sent, body.as_bytes(), "{args}");
            assert!(headers.is_empty(), "{args}");
        }

        for (headers, named) in refused_headers() {
            let args = serde_json::json!({"name": "example", "headers": headers});
            let (outcome, text, _) = engine
                .execute_proxy_tool(&args, uuid::Uuid::new_v4())
                .await
                .into_parts();
            assert_eq!(outcome, ToolResultOutcome::Error, "{args}");
            assert!(text.contains(named), "{args}: {text}");
            assert!(port.sent.lock().unwrap().is_empty(), "{args} was sent");
        }

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[test]
    fn proxy_request_resolves_names_like_the_http_route() {
        let production = include_str!("proxy.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("the module has a body before its tests");
        assert!(production.contains("dispatch_named_proxy("));
        assert!(!production.contains("resolve_proxy_target("));
        assert!(!production.contains("dispatch_proxy_request("));
    }
}

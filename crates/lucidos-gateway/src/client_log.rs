//! The picker's client diagnostics, written to the gateway's own diagnostic log.
//!
//! INVARIANT: These routes stay off `auth_api::is_public_path`, so only a
//! paired caller can write a line. The contract lives in
//! `lucidos_diagnostic_log::client`, shared with the engine route.

use crate::server::GatewayState;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use lucidos_diagnostic_log::client::{client_lines, ClientLogRequest};

pub(crate) const CLIENT_LOG_ROOT: &str = "/~/api/v1/internal";

pub(crate) fn router() -> Router<GatewayState> {
    Router::new()
        .route("/client-log", post(client_log))
        .route("/client-logs", post(client_logs))
}

async fn client_log(headers: HeaderMap, Json(body): Json<ClientLogRequest>) -> Response {
    record(&headers, std::slice::from_ref(&body))
}

async fn client_logs(headers: HeaderMap, Json(body): Json<Vec<ClientLogRequest>>) -> Response {
    record(&headers, &body)
}

fn record(headers: &HeaderMap, entries: &[ClientLogRequest]) -> Response {
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    match client_lines(entries, user_agent, &[]) {
        Ok(lines) => {
            for line in lines {
                lucidos_gateway_base::diagnostic_log::client(line);
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(reason) => (StatusCode::BAD_REQUEST, reason).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use crate::server::GatewayState;
    use axum::http::StatusCode;
    use lucidos_diagnostic_log::{writer::Record, Destination};
    use lucidos_gateway_base::auth;
    use tower::ServiceExt as _;

    const CHILD: &str = "GATEWAY_CLIENT_LOG_TEST_ROOT";
    const DEVICE_COOKIE: &str = "cred-picker";

    fn paired_state() -> GatewayState {
        let state = GatewayState::for_tests();
        state
            .seed_device_for_test(auth::PairedDevice {
                id: "device-picker".into(),
                label: "My MacBook".into(),
                credential_digest: auth::digest(DEVICE_COOKIE),
                paired_at: "2020-01-01T00:00:00Z".into(),
                last_seen_at: None,
            })
            .unwrap();
        state
    }

    async fn post(
        state: &GatewayState,
        route: &str,
        cookie: Option<&str>,
        body: String,
    ) -> StatusCode {
        let mut request = axum::extract::Request::builder()
            .method("POST")
            .uri(format!("{}{route}", super::CLIENT_LOG_ROOT))
            .header("content-type", "application/json")
            .header("user-agent", "PRIVATE_PICKER_UA");
        if let Some(value) = cookie {
            request = request.header("cookie", format!("{}={value}", state.device_cookie_name()));
        }
        crate::server::gateway_router(state.clone())
            .oneshot(request.body(axum::body::Body::from(body)).unwrap())
            .await
            .unwrap()
            .status()
    }

    fn entry(message: &str) -> serde_json::Value {
        serde_json::json!({
            "category": "error", "code": "uncaught", "message": message,
            "data": {"detail": "PRIVATE_PICKER_DATA"}
        })
    }

    async fn drive_routes() {
        let state = paired_state();
        let single = entry("PRIVATE_PAIRED").to_string();
        let batch =
            serde_json::json!([entry("PRIVATE_PAIRED"), entry("PRIVATE_PAIRED")]).to_string();
        let unpaired = serde_json::json!([entry("PRIVATE_UNPAIRED")]).to_string();
        let mut oversized = entry("PRIVATE_OVERSIZED");
        oversized["code"] = "x"
            .repeat(lucidos_diagnostic_log::client::CLIENT_LOG_MAX_FIELD_LEN + 1)
            .into();
        let mixed = serde_json::json!([entry("PRIVATE_OVERSIZED"), oversized]).to_string();

        for (route, body) in [
            ("/client-log", entry("PRIVATE_UNPAIRED").to_string()),
            ("/client-logs", unpaired),
        ] {
            assert_eq!(
                post(&state, route, None, body.clone()).await,
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                post(&state, route, Some("not-a-paired-credential"), body).await,
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            post(&state, "/client-log", Some(DEVICE_COOKIE), single).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            post(&state, "/client-logs", Some(DEVICE_COOKIE), batch).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            post(&state, "/client-logs", Some(DEVICE_COOKIE), mixed).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn only_a_paired_picker_writes_client_lines_and_a_refused_batch_writes_none() {
        if let Some(root) = std::env::var_os(CHILD) {
            lucidos_gateway_base::diagnostic_log::start(std::path::Path::new(&root)).unwrap();
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(drive_routes());
            assert!(lucidos_diagnostic_log::flush(
                std::time::Duration::from_secs(2)
            ));
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "client_log::tests::only_a_paired_picker_writes_client_lines_and_a_refused_batch_writes_none",
                "--nocapture",
            ])
            .env(CHILD, root.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = std::fs::read_to_string(
            lucidos_gateway_base::diagnostic_log::dir_for(root.path())
                .join(lucidos_diagnostic_log::writer::FILE_NAME),
        )
        .unwrap();
        let records: Vec<Record> = text
            .lines()
            .map(|line| serde_json::from_str::<Record>(line).unwrap())
            .collect();
        let owner: Vec<String> = records
            .iter()
            .map(|r| r.render(Destination::Owner))
            .collect();
        assert!(
            !owner.iter().any(|line| line.contains("PRIVATE_UNPAIRED")),
            "{owner:?}"
        );
        assert!(
            !owner.iter().any(|line| line.contains("PRIVATE_OVERSIZED")),
            "{owner:?}"
        );
        let client: Vec<&Record> = records.iter().filter(|r| r.label == "Client").collect();
        assert_eq!(client.len(), 3, "{owner:?}");
        for record in client {
            let owner = record.render(Destination::Owner);
            assert!(
                owner.contains("[Client/error]") && owner.contains("PRIVATE_PAIRED"),
                "{owner}"
            );
            let maintainer = record.render(Destination::Maintainer);
            assert!(maintainer.contains("code=uncaught"));
            assert!(!maintainer.contains("PRIVATE_"), "{maintainer}");
        }
    }
}

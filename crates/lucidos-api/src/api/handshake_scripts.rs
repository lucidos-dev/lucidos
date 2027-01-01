use super::*;
use crate::core::handshake_approvals::{self, ApprovalSource};

/// INVARIANT: Whether this request came from inside a browser.
///
/// Fetch metadata is a forbidden header set, so a page cannot add or remove
/// it, and every current browser sends it. `Origin` catches a
/// pre-fetch-metadata browser. A caller presenting neither is the CLI, the e2e
/// suite, or another process on this machine.
fn is_browser_request(headers: &HeaderMap) -> bool {
    headers.keys().any(|k| k.as_str().starts_with("sec-fetch-"))
        || headers.contains_key(axum::http::header::ORIGIN)
}

#[derive(Serialize)]
pub(super) struct HandshakeScriptState {
    path: String,
    exists: bool,
    approved: bool,
}

/// INVARIANT: The `data/scripts/`-relative path an approval is keyed by, from whatever the
/// caller typed.
///
/// Three spellings reach here and all mean one file: the `apis.json` value
/// (`scripts/auth/x.py`), the workspace-relative one (`data/scripts/auth/x.py`),
/// and an absolute path inside this workspace.
///
/// The first two are settled by `config_path_key`, which is the one decider for
/// a config value. This route once carried its own copy of that rule, and the
/// copy was the half that got the two spellings right.
fn approval_key(workspace_path: &std::path::Path, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("path is required".to_string());
    }
    let rel = match std::path::Path::new(trimmed).is_absolute() {
        true => {
            handshake_approvals::workspace_relative(workspace_path, std::path::Path::new(trimmed))
                .ok_or_else(|| format!("'{}' is outside this workspace", trimmed))?
        }
        false => handshake_approvals::config_path_key(trimmed),
    };
    if !handshake_approvals::path_is_recordable(&rel) {
        return Err(format!(
            "{:?} {}",
            raw,
            handshake_approvals::UNRECORDABLE_PATH_REASON
        ));
    }
    if crate::core::is_path_traversal(rel.strip_prefix("data/").unwrap_or(&rel)) {
        return Err(format!("'{}' must be a relative path with no '..'", raw));
    }
    if !rel.starts_with("data/scripts/") {
        return Err(format!(
            "'{}' is not a handshake script: they live under data/scripts/",
            raw
        ));
    }
    Ok(rel)
}

pub(super) async fn list_handshake_scripts(State(state): State<AppState>) -> Response {
    let paths = state
        .engine
        .proxy_port()
        .map(|port| port.handshake_script_paths(&state.workspace_path))
        .unwrap_or_default();
    let recorded = handshake_approvals::entries(&state.workspace_path);
    let scripts: Vec<HandshakeScriptState> = paths
        .into_iter()
        .map(|path| {
            let abs = state.workspace_path.join(&path);
            let bytes = std::fs::read(&abs).ok();
            HandshakeScriptState {
                approved: bytes
                    .as_ref()
                    .is_some_and(|b| recorded.get(&path).is_some_and(|a| a.approves(b))),
                exists: bytes.is_some(),
                path,
            }
        })
        .collect();
    Json(serde_json::json!({ "scripts": scripts })).into_response()
}

#[derive(Deserialize)]
pub(super) struct ApproveRequest {
    pub path: String,
    pub sha256: String,
}

/// INVARIANT: Handshake scripts receive raw secrets (ADR 0698). Agents and
/// bare callers are refused. Local-token CLI callers pass until
/// `LOCAL_TOKEN_PROVES_OWNER` wires to the ADR 0645 sandbox.
fn require_handshake_approver(headers: &HeaderMap, key: &str) -> Result<(), ApiError> {
    use crate::api::actor::{owner_attestation, OwnerAttestation};
    match owner_attestation(headers) {
        OwnerAttestation::Owner => Ok(()),
        OwnerAttestation::Agent => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!(
                "An agent cannot approve a handshake script, because it receives raw secrets. \
                 Ask the user to run `lucidos handshake approve {key}` in their own terminal."
            ),
        )),
        OwnerAttestation::Unattested if crate::api::local_auth::is_local_process(headers) => Ok(()),
        OwnerAttestation::Unattested => Err(crate::api::owner_door::unattested()),
    }
}

/// INVARIANT: POST /api/v1/handshake-scripts/approve, recording a script's current bytes
/// as approved. Non-browser callers only: this is what
/// `lucidos handshake approve` calls.
pub(super) async fn approve_handshake_script(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ApproveRequest>,
) -> Response {
    if is_browser_request(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "approving a handshake script is not something a page can do. \
                          Run `lucidos handshake approve <path>` in a terminal"
            })),
        )
            .into_response();
    }
    let key = match approval_key(&state.workspace_path, &body.path) {
        Ok(k) => k,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response()
        }
    };
    if let Err(refusal) = require_handshake_approver(&headers, &key) {
        return refusal.into_response();
    }
    // INVARIANT: Approving widens what a signer may run, so it is recorded before it is
    // done rather than after.
    let actor = match crate::api::actor::require_user_actor_response(&headers, &state.pool).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let abs = state.workspace_path.join(&key);
    let bytes = match std::fs::read(&abs) {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": format!("{}: {}", key, e) })),
            )
                .into_response()
        }
    };
    if !body
        .sha256
        .eq_ignore_ascii_case(&handshake_approvals::content_hash(&bytes))
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!(
                    "{key} changed after the approval was asked for, so it was not \
                     approved. Read it again, then approve it again."
                )
            })),
        )
            .into_response();
    }
    match handshake_approvals::record(&state.workspace_path, &key, &bytes) {
        Ok(changed) => {
            if changed {
                state
                    .engine
                    .event_bus
                    .emit_or_log(
                        crate::engine::event_bus::BusEvent::System(
                            crate::engine::event_bus::SystemEvent::HandshakeScriptApproved {
                                path: key.clone(),
                                source: ApprovalSource::Approved,
                                actor: Some(actor),
                            },
                        ),
                        "[Proxy] HandshakeScriptApproved",
                    )
                    .await;
            }
            Json(serde_json::json!({
                "approved": true,
                "path": key,
                "changed": changed,
                "base_url": handshake_approvals::scope_for(&state.workspace_path, &key),
                "injects": handshake_approvals::injects_for(&state.workspace_path, &key),
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/handshake-scripts", get(list_handshake_scripts))
        .route("/handshake-scripts/approve", post(approve_handshake_script))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::gateway_stamp::test_support::stamped_device_headers;
    use crate::core::subprocess_origin::{
        init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
    };
    use axum::http::{HeaderName, HeaderValue};

    #[test]
    fn an_approval_must_name_the_bytes_the_caller_read() {
        for value in [
            serde_json::json!({ "path": "scripts/auth/example.py" }),
            serde_json::json!({ "path": "scripts/auth/example.py", "sha256": null }),
        ] {
            assert!(serde_json::from_value::<ApproveRequest>(value).is_err());
        }
    }

    #[test]
    fn handshake_approver_refuses_agents_and_bare_callers_and_allows_owner_or_local_cli() {
        init_agent_origin_secret("handshake-approve-test-secret".to_string());
        let token = mint_agent_origin_token(Some(uuid::Uuid::new_v4()), 0, None).unwrap();
        let local = crate::api::local_auth::publish_test_local_token();
        let mut agent_headers = HeaderMap::new();
        agent_headers.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
        agent_headers.insert(
            lucidos_local_token::HEADER_LOCAL_TOKEN,
            local.parse().unwrap(),
        );
        assert_eq!(
            require_handshake_approver(&agent_headers, "data/scripts/auth/x.py")
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            require_handshake_approver(&HeaderMap::new(), "data/scripts/auth/x.py")
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        let mut local_headers = HeaderMap::new();
        local_headers.insert(
            lucidos_local_token::HEADER_LOCAL_TOKEN,
            local.parse().unwrap(),
        );
        assert!(require_handshake_approver(&local_headers, "data/scripts/auth/x.py").is_ok());
        assert!(require_handshake_approver(
            &stamped_device_headers("owner-phone"),
            "data/scripts/auth/x.py"
        )
        .is_ok());
    }

    fn hm(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn a_browser_is_recognised_however_it_asks() {
        assert!(is_browser_request(&hm(&[(
            "sec-fetch-site",
            "same-origin"
        )])));
        assert!(is_browser_request(&hm(&[("sec-fetch-mode", "cors")])));
        assert!(is_browser_request(&hm(&[(
            "origin",
            "https://localhost:5251"
        )])));
        assert!(!is_browser_request(&HeaderMap::new()));
        assert!(!is_browser_request(&hm(&[("user-agent", "lucidos-cli")])));
    }

    #[test]
    fn every_spelling_of_one_script_resolves_to_the_same_key() {
        let ws = std::path::Path::new("/ws");
        for spelling in [
            "scripts/auth/x.py",
            "data/scripts/auth/x.py",
            "/ws/data/scripts/auth/x.py",
            "  scripts/auth/x.py  ",
        ] {
            assert_eq!(
                approval_key(ws, spelling).unwrap(),
                "data/scripts/auth/x.py",
                "{spelling}"
            );
        }
    }

    #[test]
    fn approving_keys_a_config_value_the_way_the_runner_does() {
        let ws = std::path::Path::new("/ws");
        for spelling in ["scripts/auth/x.py", "data/scripts/auth/x.py"] {
            assert_eq!(
                approval_key(ws, spelling).unwrap(),
                handshake_approvals::config_path_key(spelling),
                "{spelling}"
            );
        }
    }

    #[test]
    fn a_path_outside_the_script_tree_is_refused() {
        let ws = std::path::Path::new("/ws");
        for bad in [
            "artifacts/notes.md",
            "config/apis.json",
            "scripts/../config/apis.json",
            "/etc/passwd",
            "",
            "scripts/auth/x.py\nscripts/auth/y.py",
        ] {
            assert!(approval_key(ws, bad).is_err(), "{bad} must be refused");
        }
    }

    mod guard_tests {
        #[test]
        fn the_llm_tool_surface_knows_nothing_about_approving() {
            let offenders: Vec<String> = crate::test_support::source_scan::production_sources()
                .into_iter()
                .filter(|(rel, text)| {
                    rel.starts_with("llm/tools/")
                        && text.to_lowercase().contains("handshake approve")
                })
                .map(|(rel, _)| rel)
                .collect();
            assert!(
                offenders.is_empty(),
                "an approve tool would let an app launder a script through the agent: {offenders:?}"
            );
        }
    }
}

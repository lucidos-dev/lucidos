use crate::engine::thread_events::ProviderError;

pub(crate) fn from_codex_error(error: &serde_json::Value) -> Option<ProviderError> {
    let info = error
        .get("codexErrorInfo")
        .or_else(|| error.get("codex_error_info"))?;
    let raw = match info {
        serde_json::Value::String(s) => s.as_str(),
        serde_json::Value::Object(o) if o.len() == 1 => o.keys().next()?.as_str(),
        _ => return None,
    };
    let status = info
        .as_object()
        .and_then(|o| o.values().next())
        .and_then(|fields| {
            fields
                .get("httpStatusCode")
                .or_else(|| fields.get("http_status_code"))
        })
        .and_then(serde_json::Value::as_u64)
        .and_then(|status| u16::try_from(status).ok());
    let code = to_snake_case(raw.trim());
    if code.is_empty() {
        return None;
    }
    Some(ProviderError {
        code,
        detail: codex_detail(error),
        status,
    })
}

fn codex_detail(error: &serde_json::Value) -> Option<String> {
    let details = error
        .get("additionalDetails")
        .or_else(|| error.get("additional_details"))?;
    let text = details
        .get("detailedExplanation")
        .or_else(|| details.get("detailed_explanation"))?
        .as_str()?
        .trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn to_snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::thread_events::ProviderErrorCode;
    use serde_json::json;

    #[test]
    fn the_app_server_camel_case_code_is_a_policy_block() {
        let error = json!({
            "message": "This request was blocked by our safety systems.",
            "codexErrorInfo": "misalignmentPolicyViolation",
        });
        let provider_error = from_codex_error(&error).unwrap();
        assert_eq!(provider_error.code, "misalignment_policy_violation");
        assert_eq!(
            provider_error.kind(),
            ProviderErrorCode::MisalignmentPolicyViolation
        );
        assert!(provider_error.is_policy_block());
    }

    #[test]
    fn the_rollout_snake_case_code_reads_the_same() {
        let error = json!({ "codex_error_info": "cyber_policy" });
        let provider_error = from_codex_error(&error).unwrap();
        assert_eq!(provider_error.kind(), ProviderErrorCode::CyberPolicy);
        assert!(provider_error.is_policy_block());
    }

    #[test]
    fn a_single_key_object_names_the_code_by_its_key() {
        let error =
            json!({ "codexErrorInfo": { "httpConnectionFailed": { "httpStatusCode": 502 } } });
        let provider_error = from_codex_error(&error).unwrap();
        assert_eq!(provider_error.code, "http_connection_failed");
        assert_eq!(provider_error.status, Some(502));
        assert!(!provider_error.is_policy_block());
    }

    #[test]
    fn a_connection_code_with_no_answer_has_no_status() {
        let error = json!({
            "codexErrorInfo": { "responseStreamDisconnected": { "httpStatusCode": null } }
        });
        let provider_error = from_codex_error(&error).unwrap();
        assert_eq!(provider_error.code, "response_stream_disconnected");
        assert_eq!(provider_error.status, None);
    }

    #[test]
    fn recorded_codex_frames_reach_the_shared_classifier() {
        use crate::engine::model_reachability::model_is_unreachable;
        let class = |error: serde_json::Value| {
            let typed = from_codex_error(&error);
            model_is_unreachable(error["message"].as_str().unwrap(), typed.as_ref())
        };
        let connection = |status: u16, message: &str| {
            json!({
                "message": message,
                "codexErrorInfo": { "httpConnectionFailed": { "httpStatusCode": status } },
            })
        };
        assert!(!class(connection(
            401,
            "unexpected status 401 Unauthorized: msg"
        )));
        assert!(!class(connection(
            429,
            "unexpected status 429 Too Many Requests"
        )));
        assert!(class(connection(
            502,
            "unexpected status 502 Bad Gateway: msg"
        )));
        assert!(!class(json!({
            "message": "exceeded retry limit, last status: 429 Too Many Requests",
            "codexErrorInfo": { "responseTooManyFailedAttempts": { "httpStatusCode": 429 } },
        })));
        assert!(class(json!({
            "message": "stream disconnected before completion: Transport error: network error: \
                        error decoding response body",
            "codexErrorInfo": "other",
        })));
    }

    #[test]
    fn an_unknown_code_is_kept_verbatim_and_never_blocks() {
        let error = json!({ "codexErrorInfo": "brandNewFailure" });
        let provider_error = from_codex_error(&error).unwrap();
        assert_eq!(provider_error.code, "brand_new_failure");
        assert_eq!(
            provider_error.kind(),
            ProviderErrorCode::Other("brand_new_failure".to_string())
        );
        assert!(!provider_error.is_policy_block());
    }

    #[test]
    fn no_code_means_no_provider_error() {
        let error = json!({ "message": "This request was blocked by our safety systems." });
        assert_eq!(from_codex_error(&error), None);
        assert_eq!(from_codex_error(&json!({ "codexErrorInfo": null })), None);
    }

    #[test]
    fn the_detailed_explanation_is_carried_as_detail() {
        let error = json!({
            "codexErrorInfo": "misalignmentPolicyViolation",
            "additionalDetails": { "errorType": "x", "detailedExplanation": "  Why.  " },
        });
        let provider_error = from_codex_error(&error).unwrap();
        assert_eq!(provider_error.detail.as_deref(), Some("Why."));
    }
}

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
    let code = to_snake_case(raw.trim());
    if code.is_empty() {
        return None;
    }
    Some(ProviderError {
        code,
        detail: codex_detail(error),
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
        assert!(!provider_error.is_policy_block());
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

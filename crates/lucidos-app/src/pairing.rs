use serde::Serialize;

const PAIRING_CODE_PATH: &str = "/~/api/v1/auth/pairing-code";
const REGISTER_LOCAL_APPROVAL_KEY_PATH: &str = "/~/api/v1/auth/approval-keys/register-local";

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct MintedCode {
    pub code: String,
    pub expires_in_secs: u64,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct AttestedApprovalKey {
    pub approval_key_id: String,
    pub expires_at: i64,
}

#[tauri::command]
pub fn attest_approval_key(
    device_id: String,
    approval_key_id: String,
    public_key_spki: String,
) -> Result<AttestedApprovalKey, String> {
    let port = crate::desktop::engine_port();
    let payload = serde_json::json!({
        "device_id": device_id,
        "approval_key_id": approval_key_id,
        "public_key_spki": public_key_spki,
    })
    .to_string();
    let body = crate::desktop::gateway_body(
        port,
        "POST",
        REGISTER_LOCAL_APPROVAL_KEY_PATH,
        Some(&payload),
    )
    .ok_or_else(|| format!("the gateway on port {port} refused approval-key attestation"))?;
    parse_attested_approval_key(&body)
        .ok_or_else(|| "the gateway returned no attested approval key".to_string())
}

fn parse_attested_approval_key(body: &str) -> Option<AttestedApprovalKey> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    let approval_key_id = json.get("approval_key_id")?.as_str()?.trim().to_string();
    let expires_at = json.get("expires_at")?.as_i64()?;
    if approval_key_id.is_empty() {
        return None;
    }
    Some(AttestedApprovalKey {
        approval_key_id,
        expires_at,
    })
}

#[path = "desktop_renewal.rs"]
mod renewal;

#[tauri::command]
pub fn remember_desktop_pairing(device_id: String, renewal_token: String) -> Result<(), String> {
    let path = renewal::path(crate::desktop::engine_port())?
        .ok_or("the local gateway does not support desktop renewal")?;
    let record = renewal::Record {
        device_id,
        renewal_token: crate::client_log::secret(renewal_token),
    };
    renewal::store(&path, &record).map_err(|e| format!("could not save desktop pairing: {e}"))
}

#[tauri::command]
pub fn mint_pairing_code() -> Result<MintedCode, String> {
    let port = crate::desktop::engine_port();
    renewal::mint(renewal::path(port)?.as_deref(), |record| {
        let mut request = crate::desktop::gateway_request(port, "POST", PAIRING_CODE_PATH)?;
        if let Some(record) = record {
            let token = crate::client_log::secret(record.renewal_token.clone());
            let mut header = reqwest::header::HeaderValue::from_str(&token).ok()?;
            header.set_sensitive(true);
            request = request
                .query(&[("replaces", &record.device_id)])
                .header("x-lucidos-renewal-token", header);
        }
        let response = request.body("").send().ok()?;
        Some((response.status().as_u16(), response.text().ok()?))
    })
}

fn parse_minted_code(body: &str) -> Option<MintedCode> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    let code = json
        .get("secret")
        .or_else(|| json.get("code"))?
        .as_str()?
        .trim()
        .to_string();
    if code.is_empty() {
        return None;
    }
    for key in ["secret", "code"] {
        if let Some(value) = json.get(key).and_then(serde_json::Value::as_str) {
            crate::client_log::secret(value.trim().to_string());
        }
    }
    Some(MintedCode {
        code,
        expires_in_secs: json
            .get("expires_in_secs")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(300),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_normalized_pairing_credentials_are_registered_before_return() {
        let minted =
            parse_minted_code(r#"{"code":" 31415926 ","secret":" opaque-shell-pairing-fixture "}"#)
                .unwrap();
        assert_eq!(minted.code, "opaque-shell-pairing-fixture");
        let text = lucidos_diagnostic_log::sanitize::sanitize(
            "pairing 31415926 opaque-shell-pairing-fixture",
        );
        assert!(!text.contains("31415926"));
        assert!(!text.contains("opaque-shell-pairing-fixture"));
    }

    #[test]
    fn a_minted_code_is_read_with_its_expiry() {
        let body = r#"{"code":"12345678","expires_in_secs":300}"#;
        assert_eq!(
            parse_minted_code(body),
            Some(MintedCode {
                code: "12345678".into(),
                expires_in_secs: 300
            })
        );
    }

    #[test]
    fn the_long_secret_is_preferred_over_the_short_code() {
        let body = r#"{"code":"12345678","secret":"ldp_abcdefghijklmnopqrstuvwxyz","expires_in_secs":300}"#;
        assert_eq!(
            parse_minted_code(body).map(|m| m.code).as_deref(),
            Some("ldp_abcdefghijklmnopqrstuvwxyz")
        );
    }

    #[test]
    fn the_qr_fields_are_ignored_rather_than_required() {
        let body = r#"{"code":"87654321","expires_in_secs":300,"pair_url":"x","qr_svg":"y"}"#;
        assert_eq!(parse_minted_code(body).unwrap().code, "87654321");
    }

    #[test]
    fn a_body_with_no_usable_code_is_a_miss() {
        assert!(parse_minted_code("not json").is_none());
        assert!(parse_minted_code("{}").is_none());
        assert!(parse_minted_code(r#"{"code":""}"#).is_none());
        assert!(parse_minted_code(r#"{"code":"   "}"#).is_none());
        assert!(parse_minted_code(r#"{"code":12345678}"#).is_none());
    }

    #[test]
    fn a_missing_expiry_falls_back_rather_than_failing_the_pair() {
        let minted = parse_minted_code(r#"{"code":"12345678"}"#).unwrap();
        assert_eq!(minted.expires_in_secs, 300);
    }

    #[test]
    fn the_minted_code_carries_no_local_token() {
        let minted = parse_minted_code(r#"{"code":"12345678","expires_in_secs":300}"#).unwrap();
        let wire = serde_json::to_string(&minted).unwrap();
        assert_eq!(wire, r#"{"code":"12345678","expires_in_secs":300}"#);
    }
}

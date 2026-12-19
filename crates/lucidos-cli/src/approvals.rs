use crate::gateway;
use crate::workspace::BoxError;

const OOB_CONFIRM_PATH: &str = "/~/api/v1/auth/approval-keys/oob/confirm";

pub fn cmd_confirm(code: &str, port: Option<u16>) -> Result<(), BoxError> {
    let normalized: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if normalized.len() != 8 {
        return Err("confirmation code must be 8 digits (e.g. 1234-5678)".into());
    }
    let client = gateway::client()?;
    let base = gateway::the_gateway(
        &client,
        port,
        "Pass --port to name the gateway that issued the approval confirmation code",
    )?;
    let token = lucidos_local_token::read().ok_or(
        "could not read the machine-local gateway token; run this on the machine hosting the gateway",
    )?;

    let response = client
        .post(format!("{base}{OOB_CONFIRM_PATH}"))
        .header(lucidos_local_token::HEADER_LOCAL_TOKEN, token)
        .json(&serde_json::json!({ "code": normalized }))
        .send()?;

    let status = response.status();
    let body = response.text().unwrap_or_default();
    if !status.is_success() {
        let detail = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
            .unwrap_or_else(|| format!("gateway returned HTTP {}", status.as_u16()));
        return Err(detail.into());
    }

    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let device_id = parsed
        .get("device_id")
        .and_then(|v| v.as_str())
        .unwrap_or("device");
    println!("Confirmed owner-approval session key for {device_id}.");
    Ok(())
}

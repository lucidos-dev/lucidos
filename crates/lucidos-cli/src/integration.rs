use clap::Subcommand;
use uuid::Uuid;

use crate::http::{client, send_expect_json, send_expect_success};
use crate::workspace::{BoxError, Workspace};

#[derive(Subcommand)]
pub(crate) enum IntegrationCmd {
    /// Read the branch's hand-up or standalone hardening mode.
    Mode,
    /// Start a new check attempt before running any preflight or checks.
    CheckStart,
    /// Attest that all targeted checks passed on the exact clean commit.
    Ready {
        #[arg(long)]
        attempt_id: Uuid,
        #[arg(long)]
        head_sha: String,
    },
}

pub(crate) fn run(ws: &Workspace, action: IntegrationCmd) -> Result<(), BoxError> {
    if matches!(action, IntegrationCmd::Mode) {
        let (_, _, state) = crate::hardened::fetch_marker(ws)?;
        println!("{}", mode(&state)?);
        return Ok(());
    }
    let thread: Uuid = std::env::var("LUCIDOS_THREAD_ID")
        .map_err(|_| "Integration checks run inside a Lucidos coding-agent session.")?
        .parse()?;
    let base = format!("{}/api/v1/internal/integration/{thread}", ws.base_url());
    let http = client()?;
    match action {
        IntegrationCmd::Mode => unreachable!(),
        IntegrationCmd::CheckStart => {
            let url = format!("{base}/check-start");
            let result = send_expect_json("POST", &url, http.post(&url))?;
            let id = result["attempt_id"]
                .as_str()
                .ok_or("The engine did not return an integration attempt ID.")?
                .parse::<Uuid>()?;
            println!("{id}");
        }
        IntegrationCmd::Ready {
            attempt_id,
            head_sha,
        } => {
            let url = format!("{base}/ready");
            send_expect_success(
                "POST",
                &url,
                http.post(&url).json(&serde_json::json!({
                    "attempt_id": attempt_id.to_string(),
                    "head_sha": head_sha,
                })),
            )?;
        }
    }
    Ok(())
}

fn mode(body: &serde_json::Value) -> Result<&'static str, BoxError> {
    match (
        body.get("integration_checks"),
        body["expected_tier"].as_str(),
    ) {
        (Some(serde_json::Value::Bool(true)), Some("fast")) => Ok("hand-up"),
        (Some(serde_json::Value::Bool(true)), Some("full")) => Ok("standalone"),
        (None, Some("fast" | "full")) => Ok("legacy"),
        _ => Err("The engine did not report a known integration mode.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::mode;
    use serde_json::json;

    #[test]
    fn integration_mode_does_not_treat_unknown_replies_as_old_engines() {
        for (capability, tier, expected) in
            [(true, "fast", "hand-up"), (true, "full", "standalone")]
        {
            assert_eq!(
                mode(&json!({"integration_checks": capability, "expected_tier": tier})).unwrap(),
                expected
            );
        }
        assert_eq!(mode(&json!({"expected_tier": "fast"})).unwrap(), "legacy");
        assert!(mode(&json!({"integration_checks": true})).is_err());
        assert!(mode(&json!({"integration_checks": false, "expected_tier": "fast"})).is_err());
        assert!(mode(&json!({"error": "no workspace"})).is_err());
    }
}

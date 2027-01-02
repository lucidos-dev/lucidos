use crate::{http, workspace};
use clap::Args;
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Args)]
pub(crate) struct RepairArgs {
    /// Require this exact workspace to match the engine handling the request.
    #[arg(long)]
    workspace: String,
    #[arg(long)]
    thread: Uuid,
    /// The first event sequence, inclusive.
    #[arg(long)]
    first_sequence: i64,
    /// The last event sequence, inclusive.
    #[arg(long)]
    last_sequence: i64,
    /// Request a write instead of the default dry run. Each needs its own verified-device permission.
    #[arg(long)]
    apply: bool,
}

pub(crate) fn run(args: RepairArgs) -> Result<u8, workspace::BoxError> {
    if !lucidos_gateway_constants::is_valid_workspace_id(&args.workspace)
        || args.thread.is_nil()
        || args.first_sequence <= 0
        || args.last_sequence < args.first_sequence
    {
        return Err(
            "Select a workspace, a thread and an ascending, positive sequence range".into(),
        );
    }
    let ws = workspace::resolve_from_env()?;
    let client = http::client_with_timeout(std::time::Duration::from_secs(30))?;
    // INVARIANT: No retry after an unknown result. The same request may have
    // consumed the device approval and committed the repair.
    let response = client
        .post(format!(
            "{}/api/v1/maintenance/oauth-history-repair",
            ws.base_url()
        ))
        .json(&json!({
            "expected_workspace_id": args.workspace,
            "thread_id": args.thread.to_string(),
            "first_sequence": args.first_sequence,
            "last_sequence": args.last_sequence,
            "apply": args.apply,
        }))
        .send()
        .map_err(|_| "OAuth history repair outcome unknown; do not retry automatically")?;
    let status = response.status();
    let body: Value = response
        .json()
        .map_err(|_| "OAuth history repair returned an unreadable response")?;
    if status.is_success() {
        println!("{}", serde_json::to_string(&body)?);
        return Ok(0);
    }
    if status == reqwest::StatusCode::FORBIDDEN && body["request_id"].is_string() {
        println!("{}", serde_json::to_string(&body)?);
        return Ok(75);
    }
    Err(body["error"]
        .as_str()
        .unwrap_or("OAuth history repair was refused")
        .to_string()
        .into())
}

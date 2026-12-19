use sha2::{Digest, Sha256};

use crate::Claim;

pub const AGENT_SEND_PATH: &str = "/~/api/v1/diagnostic-bundles/agent-send";
pub const HEADER_APPROVAL: &str = "x-lucidos-diagnostic-approval";

pub fn digest(body: &[u8]) -> String {
    format!("{:x}", Sha256::digest(body))
}

/// INVARIANT: An approval signs one exact request and doubles as its replay key.
pub fn claim<'a>(workspace: &'a str, permission: &'a str, digest: &'a str) -> Claim<'a> {
    Claim::DiagnosticSend {
        source_workspace: workspace,
        permission_id: permission,
        body_digest: digest,
    }
}

use sha2::{Digest, Sha256};

pub const HEADER_OWNER_APPROVAL_STAMP: &str = "x-lucidos-owner-approval-stamp";
pub const HEADER_OWNER_APPROVAL_KEY_ID: &str = "x-lucidos-owner-approval-key-id";

pub const HEADER_APPROVAL_KEY_ID: &str = "x-lucidos-approval-key-id";
pub const HEADER_APPROVAL_NONCE: &str = "x-lucidos-approval-nonce";
pub const HEADER_APPROVAL_TIMESTAMP: &str = "x-lucidos-approval-timestamp";
pub const HEADER_APPROVAL_SIGNATURE: &str = "x-lucidos-approval-signature";
pub const HEADER_APPROVAL_THREAD_ID: &str = "x-lucidos-approval-thread-id";

pub const REASON_APPROVAL_ATTESTATION_REQUIRED: &str = "approval_attestation_required";
pub const REASON_APPROVAL_SIGNATURE_INVALID: &str = "approval_signature_invalid";

pub const APPROVAL_SIGNATURE_WINDOW_SECS: u64 = 60;

const CLIENT_SIGNATURE_DOMAIN: &str = "lucidos/owner-approval/v1";
const BINDING_DIGEST_DOMAIN: &str = "lucidos/owner-approval-binding/v1";
const PAIRING_SETUP_DOMAIN: &str = "lucidos/pairing-setup/v1";

/// The decision a signed pairing mint binds. The card or request id is the
/// SHA-256 of the mint's raw query string.
pub const PAIRING_MINT_DECISION: &str = "mint";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerApprovalCardKind {
    AnswerQuestion,
    CommandPermission,
    McpPermission,
    CodingAgentPermission,
    DiagnosticSend,
    DiagnosticDownload,
    PairingMint,
}

impl OwnerApprovalCardKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AnswerQuestion => "answer-question",
            Self::CommandPermission => "command-permission",
            Self::McpPermission => "mcp-permission",
            Self::CodingAgentPermission => "coding-agent-permission",
            Self::DiagnosticSend => "diagnostic-send",
            Self::DiagnosticDownload => "diagnostic-download",
            Self::PairingMint => "pairing-mint",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerApprovalBinding<'a> {
    pub card_kind: OwnerApprovalCardKind,
    pub thread_id: &'a str,
    pub card_or_request_id: &'a str,
    pub decision: &'a str,
    pub persist_scope: &'a str,
    pub always_deny: bool,
}

impl<'a> OwnerApprovalBinding<'a> {
    pub fn canonical_client_payload(&self, nonce: &str, timestamp: u64) -> Vec<u8> {
        let always_deny = if self.always_deny { "true" } else { "false" };
        let ts = timestamp.to_string();
        encode_length_prefixed(&[
            CLIENT_SIGNATURE_DOMAIN,
            self.card_kind.as_str(),
            self.thread_id,
            self.card_or_request_id,
            self.decision,
            self.persist_scope,
            always_deny,
            nonce,
            &ts,
        ])
    }

    pub fn digest(&self) -> String {
        let always_deny = if self.always_deny { "true" } else { "false" };
        let encoded = encode_length_prefixed(&[
            BINDING_DIGEST_DOMAIN,
            self.card_kind.as_str(),
            self.thread_id,
            self.card_or_request_id,
            self.decision,
            self.persist_scope,
            always_deny,
        ]);
        let hash = Sha256::digest(encoded);
        hex_lower(&hash)
    }
}

/// What a newly paired shell signs with its bound session key to spend its
/// pairing grant: the enrollment challenge and the new credential id, both
/// base64url without padding, exactly as the gateway sent and received them.
pub fn canonical_pairing_setup_payload(challenge_b64: &str, credential_id_b64: &str) -> Vec<u8> {
    encode_length_prefixed(&[PAIRING_SETUP_DOMAIN, challenge_b64, credential_id_b64])
}

pub fn is_valid_approval_key_id(key_id: &str) -> bool {
    !key_id.is_empty()
        && key_id.len() <= 128
        && key_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn is_valid_approval_nonce(nonce: &str) -> bool {
    nonce.len() >= 16
        && nonce.len() <= 128
        && nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn encode_length_prefixed(fields: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        let prefix = format!("{}:", field.len());
        out.extend_from_slice(prefix.as_bytes());
        out.extend_from_slice(field.as_bytes());
        out.push(b'\n');
    }
    out
}

pub fn body_sha256_hex(body: &[u8]) -> String {
    let hash = Sha256::digest(body);
    hex_lower(&hash)
}

fn hex_lower(bytes: &[u8]) -> String {
    const TABLE: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(TABLE[(b >> 4) as usize] as char);
        out.push(TABLE[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_binding() -> OwnerApprovalBinding<'static> {
        OwnerApprovalBinding {
            card_kind: OwnerApprovalCardKind::CommandPermission,
            thread_id: "11111111-1111-1111-1111-111111111111",
            card_or_request_id: "req-1",
            decision: "allow",
            persist_scope: "narrow",
            always_deny: false,
        }
    }

    #[test]
    fn digest_changes_when_any_bound_field_changes() {
        let base = sample_binding();
        let base_digest = base.digest();

        let mut kind = base.clone();
        kind.card_kind = OwnerApprovalCardKind::McpPermission;
        assert_ne!(kind.digest(), base_digest);

        let mut thread = base.clone();
        thread.thread_id = "22222222-2222-2222-2222-222222222222";
        assert_ne!(thread.digest(), base_digest);

        let mut req = base.clone();
        req.card_or_request_id = "req-2";
        assert_ne!(req.digest(), base_digest);

        let mut decision = base.clone();
        decision.decision = "deny";
        assert_ne!(decision.digest(), base_digest);

        let mut scope = base.clone();
        scope.persist_scope = "broad";
        assert_ne!(scope.digest(), base_digest);

        let mut deny = base.clone();
        deny.always_deny = true;
        assert_ne!(deny.digest(), base_digest);
    }

    #[test]
    fn client_payload_binds_nonce_and_timestamp() {
        let base = sample_binding();
        let p1 = base.canonical_client_payload("nonce-aaaaaaaaaaaaaaaa", 1_700_000_000);
        let p2 = base.canonical_client_payload("nonce-bbbbbbbbbbbbbbbb", 1_700_000_000);
        let p3 = base.canonical_client_payload("nonce-aaaaaaaaaaaaaaaa", 1_700_000_001);
        assert_ne!(p1, p2);
        assert_ne!(p1, p3);
    }

    #[test]
    fn pairing_setup_payload_binds_challenge_and_credential() {
        let base = canonical_pairing_setup_payload("challenge-a", "cred-a");
        assert_ne!(
            base,
            canonical_pairing_setup_payload("challenge-b", "cred-a")
        );
        assert_ne!(
            base,
            canonical_pairing_setup_payload("challenge-a", "cred-b")
        );
        assert_ne!(
            base,
            sample_binding().canonical_client_payload("challenge-a", 0),
            "a pairing-setup proof never doubles as an approval signature"
        );
    }

    #[test]
    fn key_id_and_nonce_validators_reject_invalid_values() {
        assert!(is_valid_approval_key_id("ak_0123456789-abcdef"));
        assert!(!is_valid_approval_key_id(""));
        assert!(!is_valid_approval_key_id("bad space"));
        assert!(!is_valid_approval_key_id("bad:colon"));

        assert!(is_valid_approval_nonce("0123456789abcdef"));
        assert!(!is_valid_approval_nonce("short"));
        assert!(!is_valid_approval_nonce("0123456789abcdef!"));
    }
}

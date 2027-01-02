mod diagnostic;
pub use diagnostic::{
    DiagnosticDelivery, HEADER_DIAGNOSTIC_DELIVERY, HEADER_DIAGNOSTIC_DIGEST,
    HEADER_DIAGNOSTIC_ORIGIN,
};

use std::io::BufRead;

use hmac::{Hmac, Mac};
use sha2::Sha256;

pub mod diagnostic_send;
pub mod frontend_preview;
pub mod owner_approval;
pub mod remote_start;
pub mod restart_span;
pub mod row_stream;
pub mod workspace_client;
pub mod workspace_operation;

pub const HEADER_GATEWAY_STAMP: &str = "x-lucidos-gateway-stamp";

pub const ENV_STAMP_KEY_ON_STDIN: &str = "LUCIDOS_STAMP_KEY_ON_STDIN";

pub const ENV_STARTED_BY_GATEWAY: &str = "LUCIDOS_STARTED_BY_GATEWAY";

pub const WINDOW_SECS: u64 = 60;

pub const HEADER_DEVICE_SESSION: &str = "x-lucidos-device-session";

pub const MAX_SESSION_SECS: u64 = 4 * 60 * 60;

pub const DEFAULT_SESSION_SECS: u64 = 2 * 60 * 60;

pub fn is_valid_session_device_id(device_id: &str) -> bool {
    !device_id.is_empty()
        && device_id.len() <= 256
        && device_id.bytes().all(|b| b.is_ascii_graphic() && b != b'`')
}

const KEY_BYTES: usize = 32;

const DOMAIN: &str = "lucidos/gateway-stamp/v1";

const WIRE_VERSION: &str = "v1";

type HmacSha256 = Hmac<Sha256>;

pub struct StampKey([u8; KEY_BYTES]);

impl std::fmt::Debug for StampKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StampKey(<redacted>)")
    }
}

pub const HEADER_CALLER_WORKSPACE: &str = "x-lucidos-caller-workspace";

pub const HEADER_CALLER_THREAD: &str = "x-lucidos-caller-thread";

pub const HEADER_CALLER_VERDICT: &str = "x-lucidos-caller-verdict";

pub const REASON_NO_GATEWAY: &str = "no_gateway";

pub const REASON_WORKSPACE_NOT_ON_THIS_GATEWAY: &str = "workspace_not_on_this_gateway";

pub const WORKSPACE_CALLS_PATH: &str = "/workspace-calls";

pub fn workspace_call_path(target: &str) -> Option<String> {
    is_plain_target(target).then(|| format!("{WORKSPACE_CALLS_PATH}/{target}/chat/stream"))
}

pub fn is_plain_target(target: &str) -> bool {
    !target.is_empty()
        && target != "."
        && target != ".."
        && target
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim<'a> {
    DiagnosticDelivery {
        target_workspace: &'a str,
        origin: &'a str,
        delivery_key: &'a str,
        body_digest: &'a str,
    },
    DiagnosticSend {
        source_workspace: &'a str,
        permission_id: &'a str,
        body_digest: &'a str,
    },
    Device {
        workspace_id: &'a str,
        device_id: &'a str,
    },
    DeviceSession {
        workspace_id: &'a str,
        device_id: &'a str,
        expires_at: u64,
    },
    WorkspaceCall {
        target_workspace: &'a str,
        caller_workspace: &'a str,
        caller_thread_id: &'a str,
        verdict: &'a str,
    },
    WorkspaceOperation(workspace_operation::WorkspaceOperationClaim<'a>),
    RemoteStart {
        target_workspace: &'a str,
        nonce: &'a str,
        setting: remote_start::RemoteStartSetting,
        pairing_id: &'a str,
        pairing_label: &'a str,
    },
    OwnerApproval {
        workspace_id: &'a str,
        device_id: &'a str,
        approval_key_id: &'a str,
        binding_digest: &'a str,
    },
    BrowserOrigin {
        workspace_id: &'a str,
        device_id: &'a str,
        origin: &'a str,
    },
}

impl Claim<'_> {
    fn signed_fields(&self) -> (&'static str, Vec<String>) {
        match self {
            Claim::DiagnosticDelivery {
                target_workspace,
                origin,
                delivery_key,
                body_digest,
            } => (
                "diagnostic-delivery",
                vec![
                    target_workspace.to_string(),
                    origin.to_string(),
                    delivery_key.to_string(),
                    body_digest.to_string(),
                ],
            ),
            Claim::DiagnosticSend {
                source_workspace,
                permission_id,
                body_digest,
            } => (
                "diagnostic-send",
                vec![
                    source_workspace.to_string(),
                    permission_id.to_string(),
                    body_digest.to_string(),
                ],
            ),
            Claim::WorkspaceOperation(operation) => operation.signed_fields(),
            Claim::RemoteStart {
                target_workspace,
                nonce,
                setting,
                pairing_id,
                pairing_label,
            } => (
                "remote-start",
                vec![
                    target_workspace.to_string(),
                    nonce.to_string(),
                    setting.as_str().to_string(),
                    pairing_id.to_string(),
                    pairing_label.to_string(),
                ],
            ),
            Claim::Device {
                workspace_id,
                device_id,
            } => (
                "device",
                vec![workspace_id.to_string(), device_id.to_string()],
            ),
            Claim::DeviceSession {
                workspace_id,
                device_id,
                expires_at,
            } => (
                "device-session",
                vec![
                    workspace_id.to_string(),
                    device_id.to_string(),
                    expires_at.to_string(),
                ],
            ),
            Claim::WorkspaceCall {
                target_workspace,
                caller_workspace,
                caller_thread_id,
                verdict,
            } => (
                "workspace-call",
                vec![
                    target_workspace.to_string(),
                    caller_workspace.to_string(),
                    caller_thread_id.to_string(),
                    verdict.to_string(),
                ],
            ),
            Claim::OwnerApproval {
                workspace_id,
                device_id,
                approval_key_id,
                binding_digest,
            } => (
                "owner-approval",
                vec![
                    workspace_id.to_string(),
                    device_id.to_string(),
                    approval_key_id.to_string(),
                    binding_digest.to_string(),
                ],
            ),
            Claim::BrowserOrigin {
                workspace_id,
                device_id,
                origin,
            } => (
                "browser-origin",
                vec![
                    workspace_id.to_string(),
                    device_id.to_string(),
                    origin.to_string(),
                ],
            ),
        }
    }
}

impl StampKey {
    pub fn generate() -> std::io::Result<Self> {
        let hex = lucidos_local_token::mint_hex(KEY_BYTES)?;
        Self::from_hex(&hex).ok_or_else(|| std::io::Error::other("minted key is not hex"))
    }

    pub fn handover_line(&self) -> String {
        let mut line = hex(&self.0);
        line.push('\n');
        line
    }

    pub fn read_handover(mut reader: impl BufRead) -> Option<Self> {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        Self::from_hex(line.trim_end_matches(['\n', '\r']))
    }

    fn from_hex(text: &str) -> Option<Self> {
        if text.len() != KEY_BYTES * 2 || !text.is_ascii() {
            return None;
        }
        let mut key = [0u8; KEY_BYTES];
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self(key))
    }

    pub fn sign(&self, claim: Claim<'_>, now_unix: u64) -> String {
        format!(
            "{WIRE_VERSION}.{now_unix}.{}",
            hex(&self.mac(claim, now_unix))
        )
    }

    pub fn sign_now(&self, claim: Claim<'_>) -> String {
        self.sign(claim, now_unix())
    }

    pub fn verify(&self, stamp: &str, claim: Claim<'_>, now_unix: u64) -> bool {
        if matches!(claim, Claim::DeviceSession { .. }) {
            return false;
        }
        let mut parts = stamp.split('.');
        let (Some(WIRE_VERSION), Some(at), Some(presented), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let Ok(at) = at.parse::<u64>() else {
            return false;
        };
        if at.abs_diff(now_unix) > WINDOW_SECS {
            return false;
        }
        lucidos_local_token::ct_eq(presented, &hex(&self.mac(claim, at)))
    }

    pub fn verify_now(&self, stamp: &str, claim: Claim<'_>) -> bool {
        self.verify(stamp, claim, now_unix())
    }

    pub fn sign_session(
        &self,
        workspace_id: &str,
        device_id: &str,
        minted_at: u64,
        ttl_secs: u64,
    ) -> Option<String> {
        if ttl_secs == 0 || ttl_secs > MAX_SESSION_SECS {
            return None;
        }
        let expires_at = minted_at.checked_add(ttl_secs)?;
        let claim = Claim::DeviceSession {
            workspace_id,
            device_id,
            expires_at,
        };
        Some(format!(
            "{WIRE_VERSION}.{minted_at}.{expires_at}.{}",
            hex(&self.mac(claim, minted_at))
        ))
    }

    pub fn verify_session(
        &self,
        session: &str,
        workspace_id: &str,
        device_id: &str,
        now_unix: u64,
    ) -> bool {
        let mut parts = session.split('.');
        let (Some(WIRE_VERSION), Some(at), Some(expiry), Some(presented), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return false;
        };
        let (Ok(at), Ok(expires_at)) = (at.parse::<u64>(), expiry.parse::<u64>()) else {
            return false;
        };
        let Some(lifetime) = expires_at.checked_sub(at) else {
            return false;
        };
        if lifetime == 0 || lifetime > MAX_SESSION_SECS || now_unix < at || now_unix > expires_at {
            return false;
        }
        let claim = Claim::DeviceSession {
            workspace_id,
            device_id,
            expires_at,
        };
        lucidos_local_token::ct_eq(presented, &hex(&self.mac(claim, at)))
    }

    fn mac(&self, claim: Claim<'_>, at: u64) -> [u8; 32] {
        let (kind, fields) = claim.signed_fields();
        let mut mac = HmacSha256::new_from_slice(&self.0).expect("HMAC takes any key length");
        for field in [DOMAIN, kind, &at.to_string()]
            .into_iter()
            .chain(fields.iter().map(String::as_str))
        {
            mac.update(field.len().to_string().as_bytes());
            mac.update(b":");
            mac.update(field.as_bytes());
        }
        mac.finalize().into_bytes().into()
    }
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[cfg(test)]
#[path = "workspace_operation_tests.rs"]
mod workspace_operation_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICE: Claim<'static> = Claim::Device {
        workspace_id: "dev",
        device_id: "d1",
    };

    #[test]
    fn sessions_bind_the_device_workspace_key_and_time() {
        let key = key();
        let session = key
            .sign_session("work", "d1", 1_000, DEFAULT_SESSION_SECS)
            .unwrap();
        for now in [1_000, 1_000 + DEFAULT_SESSION_SECS] {
            assert!(key.verify_session(&session, "work", "d1", now));
        }
        for now in [999, 1_001 + DEFAULT_SESSION_SECS] {
            assert!(!key.verify_session(&session, "work", "d1", now));
        }
        assert!(!key.verify_session(&session, "other", "d1", 1_000));
        assert!(!key.verify_session(&session, "work", "d2", 1_000));
        assert!(!StampKey::generate()
            .unwrap()
            .verify_session(&session, "work", "d1", 1_000));
        assert!(key
            .sign_session("work", "d1", 1_000, MAX_SESSION_SECS)
            .is_some());
        assert!(key
            .sign_session("work", "d1", 1_000, MAX_SESSION_SECS + 1)
            .is_none());
        assert!(key.sign_session("work", "d1", u64::MAX, 1).is_none());
        assert!(key.sign_session("work", "d1", 1_000, 0).is_none());
    }

    #[test]
    fn session_wire_tampering_and_cross_kind_verification_fail() {
        let key = key();
        let session = key
            .sign_session("dev", "d1", 1_000, DEFAULT_SESSION_SECS)
            .unwrap();
        assert!(!key.verify(&session, DEVICE, 1_000));
        assert!(!key.verify(&session, CALL, 1_000));
        assert!(!key.verify_session(&key.sign(DEVICE, 1_000), "dev", "d1", 1_000));
        assert!(!key.verify_session(&key.sign(CALL, 1_000), "dev", "d1", 1_000));
        for bad in [
            String::new(),
            format!("{session}.extra"),
            session.replacen("v1.", "v2.", 1),
            session.replacen(".1000.", ".1001.", 1),
            session.replacen(".8200.", ".8201.", 1),
            "v1.not-a-time.8200.00".into(),
            "v1.1000.not-a-time.00".into(),
        ] {
            assert!(!key.verify_session(&bad, "dev", "d1", 1_001));
        }
        let claim = Claim::DeviceSession {
            workspace_id: "dev",
            device_id: "d1",
            expires_at: 1_001 + MAX_SESSION_SECS,
        };
        let too_long = format!(
            "v1.1000.{}.{}",
            1_001 + MAX_SESSION_SECS,
            hex(&key.mac(claim, 1_000))
        );
        assert!(!key.verify_session(&too_long, "dev", "d1", 1_000));
        assert!(!key.verify(&key.sign(claim, 1_000), claim, 1_000));
        let reversed = Claim::DeviceSession {
            workspace_id: "dev",
            device_id: "d1",
            expires_at: 999,
        };
        let reversed_wire = format!("v1.1000.999.{}", hex(&key.mac(reversed, 1_000)));
        assert!(!key.verify_session(&reversed_wire, "dev", "d1", 1_000));
    }

    fn key() -> StampKey {
        StampKey::generate().expect("entropy")
    }

    #[test]
    fn a_stamp_verifies_for_its_own_claim() {
        let key = key();
        let stamp = key.sign(DEVICE, 1_000);
        assert!(key.verify(&stamp, DEVICE, 1_000));
        assert!(key.verify(&stamp, DEVICE, 1_000 + WINDOW_SECS));
    }

    #[test]
    fn a_stamp_does_not_verify_for_another_device_or_workspace() {
        let key = key();
        let stamp = key.sign(DEVICE, 1_000);
        let other_device = Claim::Device {
            workspace_id: "dev",
            device_id: "d2",
        };
        let other_workspace = Claim::Device {
            workspace_id: "work2",
            device_id: "d1",
        };
        assert!(!key.verify(&stamp, other_device, 1_000));
        assert!(!key.verify(&stamp, other_workspace, 1_000));
    }

    #[test]
    fn a_field_boundary_cannot_shift() {
        let key = key();
        let stamp = key.sign(
            Claim::Device {
                workspace_id: "ab",
                device_id: "c",
            },
            1_000,
        );
        let shifted = Claim::Device {
            workspace_id: "a",
            device_id: "bc",
        };
        assert!(!key.verify(&stamp, shifted, 1_000));
    }

    #[test]
    fn another_engines_key_does_not_verify() {
        let stamp = key().sign(DEVICE, 1_000);
        assert!(!key().verify(&stamp, DEVICE, 1_000));
    }

    #[test]
    fn an_expired_or_future_stamp_does_not_verify() {
        let key = key();
        let stamp = key.sign(DEVICE, 1_000);
        assert!(!key.verify(&stamp, DEVICE, 1_000 + WINDOW_SECS + 1));
        assert!(!key.verify(&stamp, DEVICE, 1_000 - WINDOW_SECS - 1));
    }

    #[test]
    fn an_edited_timestamp_does_not_verify() {
        let key = key();
        let stamp = key.sign(DEVICE, 1_000);
        let edited = stamp.replacen(".1000.", ".1001.", 1);
        assert_ne!(stamp, edited);
        assert!(!key.verify(&edited, DEVICE, 1_000));
    }

    #[test]
    fn malformed_stamps_do_not_verify() {
        let key = key();
        let good = key.sign(DEVICE, 1_000);
        let extra_part = format!("{good}.extra");
        let other_version = good.replacen("v1.", "v2.", 1);
        for bad in [
            "",
            "v1",
            "v1.1000",
            "v2.1000.00",
            extra_part.as_str(),
            other_version.as_str(),
            "v1.notanumber.00",
        ] {
            assert!(!key.verify(bad, DEVICE, 1_000), "{bad:?}");
        }
    }

    #[test]
    fn the_handover_line_round_trips() {
        let key = key();
        let line = key.handover_line();
        assert!(line.ends_with('\n'));
        let read = StampKey::read_handover(line.as_bytes()).expect("a well-formed line");
        let stamp = key.sign(DEVICE, 1_000);
        assert!(read.verify(&stamp, DEVICE, 1_000));
    }

    #[test]
    fn a_broken_handover_leaves_no_key() {
        let short = "a".repeat(63);
        let not_hex = "g".repeat(64);
        for bad in ["", "\n", "zz\n", short.as_str(), not_hex.as_str()] {
            assert!(StampKey::read_handover(bad.as_bytes()).is_none(), "{bad:?}");
        }
    }

    const CALL: Claim<'static> = Claim::WorkspaceCall {
        target_workspace: "work2",
        caller_workspace: "dev",
        caller_thread_id: "t1",
        verdict: "allowed",
    };

    #[test]
    fn a_workspace_call_verifies_only_for_its_own_fields() {
        let key = key();
        let stamp = key.sign(CALL, 1_000);
        assert!(key.verify(&stamp, CALL, 1_000));
        let Claim::WorkspaceCall {
            target_workspace,
            caller_workspace,
            caller_thread_id,
            verdict,
        } = CALL
        else {
            unreachable!()
        };
        for other in [
            Claim::WorkspaceCall {
                target_workspace: "dev",
                caller_workspace,
                caller_thread_id,
                verdict,
            },
            Claim::WorkspaceCall {
                target_workspace,
                caller_workspace: "work3",
                caller_thread_id,
                verdict,
            },
            Claim::WorkspaceCall {
                target_workspace,
                caller_workspace,
                caller_thread_id: "t2",
                verdict,
            },
            Claim::WorkspaceCall {
                target_workspace,
                caller_workspace,
                caller_thread_id,
                verdict: "unattested",
            },
        ] {
            assert!(!key.verify(&stamp, other, 1_000), "{other:?}");
        }
    }

    #[test]
    fn a_device_stamp_never_verifies_as_a_workspace_call() {
        let key = key();
        let device = Claim::Device {
            workspace_id: "work2",
            device_id: "dev",
        };
        assert!(!key.verify(&key.sign(device, 1_000), CALL, 1_000));
        assert!(!key.verify(&key.sign(CALL, 1_000), device, 1_000));
    }

    #[test]
    fn only_a_plain_name_gets_a_workspace_call_path() {
        assert_eq!(
            workspace_call_path("work-2_a.b").as_deref(),
            Some("/workspace-calls/work-2_a.b/chat/stream")
        );
        for bad in ["", ".", "..", "a/b", "a?b", "a b", "a%2f"] {
            assert_eq!(workspace_call_path(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_fixed_key_signs_the_pinned_vector() {
        let key = StampKey::from_hex(&"ab".repeat(32)).expect("a fixed test key");
        assert_eq!(
            key.sign(DEVICE, 1_000),
            "v1.1000.fa40792259c9d99bff467c50b8b976de3da76e0b92c9a69360d5917c49bfa3c4"
        );
    }

    #[test]
    fn owner_approval_claim_binds_workspace_device_key_and_digest() {
        let key = key();
        let claim = Claim::OwnerApproval {
            workspace_id: "dev",
            device_id: "device-1",
            approval_key_id: "ak_1",
            binding_digest: "deadbeef",
        };
        let stamp = key.sign(claim, 1_000);
        assert!(key.verify(&stamp, claim, 1_000));
        assert!(!key.verify(&stamp, DEVICE, 1_000));
        for other in [
            Claim::OwnerApproval {
                workspace_id: "other",
                device_id: "device-1",
                approval_key_id: "ak_1",
                binding_digest: "deadbeef",
            },
            Claim::OwnerApproval {
                workspace_id: "dev",
                device_id: "device-2",
                approval_key_id: "ak_1",
                binding_digest: "deadbeef",
            },
            Claim::OwnerApproval {
                workspace_id: "dev",
                device_id: "device-1",
                approval_key_id: "ak_2",
                binding_digest: "deadbeef",
            },
            Claim::OwnerApproval {
                workspace_id: "dev",
                device_id: "device-1",
                approval_key_id: "ak_1",
                binding_digest: "cafebabe",
            },
        ] {
            assert!(!key.verify(&stamp, other, 1_000), "{other:?}");
        }
    }

    #[test]
    fn debug_never_prints_the_key() {
        let key = key();
        let printed = format!("{key:?}");
        assert_eq!(printed, "StampKey(<redacted>)");
        assert!(!printed.contains(key.handover_line().trim()));
    }
}
